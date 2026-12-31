<script lang="ts">
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { ApiRequestError, core } from '#lib/api/client.js';
	import type { RunDetail, RunStep, RunSummary, UpgradeDecision } from '#lib/api/types.js';
	import { effectiveTimeZone, spaceTree } from '#lib/app/app.svelte.js';
	import { personName } from '#lib/app/people.svelte.js';
	import { ago, clock, clockSeconds, duration, plural } from '#lib/domain/format.js';
	import {
		defaultStep,
		endReason,
		statusHead,
		statusWords,
		structuredWords,
		isJsonText,
		stepKey,
		stepTitle,
		errorEnvelope,
		envelopeWords,
		stopReason,
		explanation,
		runActions,
		timeline,
		waitReason
	} from '#lib/domain/run.js';
	import {
		describeRunPermissions,
		isNarrowedPermissions,
		permissionRefusal,
		referencedConnectionIds
	} from '#lib/domain/run-permissions.js';
	import { can } from '#lib/app/session.svelte.js';
	import { aiRunSummary, aiStepView, isAiStep } from '#lib/domain/ai-step.js';
	import { isEvalOutput, parseEvalOutput } from '#lib/domain/eval-run.js';
	import {
		appendStreamChunk,
		emptyStreamState,
		hydrateStreamFromEvents,
		type AiStreamState
	} from '#lib/domain/ai-stream.js';
	import { parseScopeIterationIndex, pendingChildDecisions } from '#lib/domain/run-tree.js';
	import { logStepView, stepStatusWords } from '#lib/studio/run-words.js';
	import BlobPreviewList from '#lib/blobs/BlobPreviewList.svelte';
	import { collectBlobRefs, formatBytes, isBlobRef } from '#lib/domain/blob-ref.js';
	import { humanise } from '#lib/domain/decisions.js';
	import Dialog from '#lib/ui/Dialog.svelte';
	import { runStatusLabel } from '#lib/domain/status.js';
	import { topics } from '#lib/domain/topics.js';
	import { minCursor } from '#lib/live/resource.js';
	import { REFETCH, useLive } from '#lib/live/use-live.svelte.js';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';
	import Placeholder from '#lib/ui/Placeholder.svelte';
	import Status from '#lib/ui/Status.svelte';
	import AiRunSummaryCard from './AiRunSummaryCard.svelte';
	import AiStepInspector from './AiStepInspector.svelte';
	import ChildRunsSection from './ChildRunsSection.svelte';
	import EvalResultsView from './EvalResultsView.svelte';
	import LabelStatus from './LabelStatus.svelte';
	import RunStepList from './RunStepList.svelte';
	import UpgradeRunDialog from './UpgradeRunDialog.svelte';
	import { runWhen, stepInputs, stepOutputs } from '#lib/studio/run-words.js';
	import {
		dayWords,
		holderWords,
		isWaitingTurn,
		recordHref,
		starterColumn,
		turnedAway,
		turnedAwayEnded,
		turnedAwayExplanation,
		waitingExplanation,
		whenWords
	} from './run-label';

	// One run, step by step (10). Live on run:<id>: each step changes in place.
	let { runId }: { runId: string } = $props();
	const tz = $derived(effectiveTimeZone());

	let scopeRefreshTimer: ReturnType<typeof setTimeout> | null = null;
	function scheduleScopeRefresh() {
		if (scopeRefreshTimer) return;
		scopeRefreshTimer = setTimeout(() => {
			scopeRefreshTimer = null;
			void live.refresh();
		}, 400);
	}
	$effect(() => {
		void runId;
		return () => {
			if (scopeRefreshTimer) {
				clearTimeout(scopeRefreshTimer);
				scopeRefreshTimer = null;
			}
		};
	});

	const live = useLive<{
		run: RunDetail;
		steps: RunStep[];
		stream: AiStreamState;
		streamCursor: string;
	}>(() => ({
		topics: [topics.run(runId)],
		load: async () => {
			const run = await core.run(runId);
			const steps = await core.steps(run.data.workflowId, runId, {
				expandScopes: true,
				limit: 1000
			});
			let stream = emptyStreamState();
			let streamCursor = '';
			if (steps.data.steps.some((s) => isAiStep(s))) {
				const evRes = await core
					.stepEvents(run.data.workflowId, runId, {
						subtype: 'ai.output',
						sortOrder: 'asc',
						limit: 1000
					})
					.catch(() => null);
				if (evRes) {
					stream = hydrateStreamFromEvents(evRes.data.events);
					streamCursor = evRes.cursor ?? '';
				}
			}
			return {
				data: { run: run.data, steps: steps.data.steps, stream, streamCursor },
				cursor: minCursor(run.cursor, steps.cursor)
			};
		},
		apply: (d, e) => {
			if (e.type === 'run.changed' && e.data.run.id === runId) {
				// A new status brings detail-only fields with it (end reason, state): refetch.
				const r = e.data.run;
				// Waiting its turn ends without a new status: the phase comes with the detail.
				if (r.status !== d.run.status || d.run.executionPhase === 'waiting_for_label') {
					return REFETCH;
				}
				return {
					...d,
					run: {
						...d.run,
						...r,
						failedStep:
							r.status === 'failed'
								? (d.steps.find((s) => s.status === 'failed')?.number ?? d.run.failedStep)
								: null
					}
				};
			}
			if (e.type === 'run.output' && e.data.runId === runId) {
				if (d.streamCursor && e.cursor && e.cursor <= d.streamCursor) {
					return d;
				}
				const stream = appendStreamChunk(d.stream, e.data.output);
				if (
					e.data.output.done &&
					d.steps.some(
						(s) => s.stepType === 'While' || s.stepType === 'Split' || Boolean(s.scopeId)
					)
				) {
					scheduleScopeRefresh();
				}
				return { ...d, stream };
			}
			if (e.type === 'run.step' && e.data.runId === runId) {
				const incoming = e.data.step;
				const incomingKey = stepKey(incoming);
				const matchFn = (s: RunStep) =>
					incoming.scopeId
						? stepKey(s) === incomingKey
						: !s.scopeId && s.stepId === incoming.stepId;
				const exists = d.steps.some(matchFn);
				const steps = exists
					? d.steps.map((s) => (matchFn(s) ? incoming : s))
					: [...d.steps, incoming];
				if (
					!incoming.scopeId &&
					((incoming.iterationStats?.total ?? 0) > 1 ||
						incoming.stepType === 'While' ||
						incoming.stepType === 'Split' ||
						d.steps.some((s) => Boolean(s.scopeId)))
				) {
					scheduleScopeRefresh();
				}
				return { ...d, steps };
			}
			return d;
		}
	}));

	const run = $derived(live.data?.run);
	const stream = $derived(live.data?.stream ?? emptyStreamState());
	let extraScopedSteps = $state.raw<RunStep[]>([]);
	$effect(() => {
		void runId;
		void live.data?.steps;
		extraScopedSteps = [];
	});
	const steps = $derived.by(() => {
		const base = live.data?.steps ?? [];
		if (extraScopedSteps.length === 0) return base;
		const seen = new Set(base.map((s) => stepKey(s)));
		const added = extraScopedSteps.filter((s) => !seen.has(stepKey(s)));
		return added.length > 0 ? [...base, ...added] : base;
	});

	async function loadScope(scopeId: string) {
		if (!run) return;
		const res = await core.steps(run.workflowId, runId, { scopeId, limit: 200 });
		const existing = new Set(steps.map((s) => stepKey(s)));
		const fresh = res.data.steps.filter((s) => !existing.has(stepKey(s)));
		if (fresh.length > 0) {
			extraScopedSteps = [...extraScopedSteps, ...fresh];
		}
	}

	const notFound = $derived(
		!run && live.error instanceof ApiRequestError && live.error.status === 404
	);
	let selectedKey = $state<string | null>(null);
	$effect(() => {
		void runId;
		selectedKey = null;
	});
	// The failed step is selected by default, and stays selected while the run changes.
	$effect(() => {
		if (selectedKey === null && steps.length) {
			const def = defaultStep(steps);
			selectedKey = def ? stepKey(def) : null;
		}
	});
	const selected = $derived(steps.find((s) => stepKey(s) === selectedKey) ?? defaultStep(steps));
	const activeSelectedKey = $derived(selected ? stepKey(selected) : null);
	const selectedAi = $derived(selected ? aiStepView(selected) : null);
	const aiSummary = $derived(run ? aiRunSummary(run, steps) : null);
	const evalSummary = $derived(
		run?.outputs !== undefined && run?.outputs !== null && isEvalOutput(run.outputs)
			? parseEvalOutput(run.outputs)
			: null
	);
	const selectedInputBlobs = $derived(selected ? collectBlobRefs(stepInputs(selected)) : []);
	const selectedOutputBlobs = $derived(selected ? collectBlobRefs(stepOutputs(selected)) : []);
	const runInputBlobs = $derived(
		run?.inputs !== undefined && run?.inputs !== null ? collectBlobRefs(run.inputs) : []
	);
	const runOutputBlobs = $derived(
		run?.outputs !== undefined && run?.outputs !== null ? collectBlobRefs(run.outputs) : []
	);
	const bars = $derived(timeline(steps));
	const label = $derived(run ? runStatusLabel(run.status) : null);
	// Records (16): a run waiting its turn for its label, or a start turned away for it.
	const away = $derived(run ? turnedAway(run) : null);
	const waitingTurn = $derived(run ? isWaitingTurn(run) : false);
	const recordLabel = $derived(run?.waitingFor?.label || run?.runLabel || away?.label || '');
	/** The run this one is about: the one it waits for, or the one that had its label. */
	let other = $state<RunSummary | null>(null);
	/** The runs waiting ahead of this one (waiting its turn). */
	let aheadFrom = $state<string | null>(null);
	// Looked up once per change of what the run waits for or was turned away by, not per event.
	const lookupKey = $derived(
		run && (waitingTurn || away)
			? [run.id, run.waitingFor?.holder, run.waitingFor?.ahead, away?.why, away?.holder].join('|')
			: ''
	);
	let lookupSeq = 0;
	$effect(() => {
		const key = lookupKey;
		const seq = ++lookupSeq;
		const current = () => seq === lookupSeq;
		other = null;
		aheadFrom = null;
		if (!key) return;
		const r = untrack(() => run);
		const a = untrack(() => away);
		const waits = untrack(() => waitingTurn);
		const forLabel = untrack(() => recordLabel);
		if (!r) return;
		const holder = waits ? (r.waitingFor?.holder ?? null) : (a?.holder ?? null);
		if (holder) {
			void core
				.run(holder)
				.then((res) => {
					if (current()) other = res.data;
				})
				.catch(() => {});
		} else if (a?.why === 'used' && a.label) {
			// Only once: the run that used the label is its latest finished one.
			void core
				.runs({
					workflowId: r.workflowId,
					runLabel: a.label,
					show: 'completed',
					range: 'custom',
					size: 1
				})
				.then((res) => {
					if (current()) other = res.data.content[0] ?? null;
				})
				.catch(() => {});
		}
		if (waits && (r.waitingFor?.ahead ?? 0) > 0 && forLabel) {
			void core
				.runs({
					workflowId: r.workflowId,
					runLabel: forLabel,
					show: 'running',
					range: 'custom',
					size: 50
				})
				.then((res) => {
					const before = res.data.content
						.filter((x) => x.id !== r.id && x.id !== holder && x.startedAt < r.startedAt)
						.sort((x, y) => x.startedAt.localeCompare(y.startedAt));
					if (current()) aheadFrom = before[0]?.startedAt ?? null;
				})
				.catch(() => {});
		}
	});
	const ahead = $derived(run?.waitingFor?.ahead ?? 0);
	const explain = $derived.by(() => {
		if (!run) return null;
		if (waitingTurn) {
			return {
				text: waitingExplanation(recordLabel, other, ahead, tz),
				tone: 'plain' as const
			};
		}
		if (away) return { text: turnedAwayExplanation(away, other, tz), tone: 'plain' as const };
		return explanation(run, steps, (iso) => clock(iso, tz));
	});
	let busy = $state(false);
	let error = $state<string | null>(null);

	$effect(() => {
		if (!run) return;
		const tree = spaceTree();
		const extra = [
			{ label: run.workflowName, href: `/workflows/${run.workflowId}` },
			{ label: run.id, mono: true }
		];
		setPage({ scope: tree.get(run.spaceId) ? { spaceId: run.spaceId } : null, extra });
	});

	async function retry() {
		if (!run?.failedStep) return;
		confirming = null;
		busy = true;
		error = null;
		try {
			await core.retry(run.id, run.failedStep);
			// Retried-at and from-which-step come with the detail; steps keep arriving live.
			await live.refresh();
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'The run could not be retried.';
		} finally {
			busy = false;
		}
	}
	async function again() {
		if (!run) return;
		confirming = null;
		busy = true;
		try {
			const res = await core.replay(run.id);
			await goto(`/runs/${res.data.instanceId}`);
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'The run could not be started again.';
		} finally {
			busy = false;
		}
	}

	// Controls by state (10), each behind workflow:execute (03).
	const actions = $derived(run ? runActions(run) : null);
	const mayRun = $derived(can('workflow:execute'));
	let liveWorkflowVersion = $state<number | null>(null);
	let upgradeOpen = $state(false);
	$effect(() => {
		const wfId = run?.workflowId;
		const isUpgradeable = run?.status === 'suspended' || run?.status === 'paused';
		if (!wfId || !isUpgradeable || !mayRun) {
			liveWorkflowVersion = null;
			return;
		}
		let stale = false;
		void core
			.workflowOverview(wfId)
			.then((r) => {
				if (!stale) liveWorkflowVersion = r.data.version;
			})
			.catch(() => {
				if (!stale) liveWorkflowVersion = null;
			});
		return () => {
			stale = true;
		};
	});
	const runEffectiveVersion = $derived(run ? (run.usedVersion ?? run.version) : 0);
	const canUpgradeRun = $derived(
		Boolean(
			run &&
			(run.status === 'suspended' || run.status === 'paused') &&
			mayRun &&
			liveWorkflowVersion !== null &&
			liveWorkflowVersion > runEffectiveVersion
		)
	);
	let confirming = $state<'pause' | 'stop' | 'again' | 'restart' | 'retry' | null>(null);
	let pausedNote = $state<string | null>(null);
	let copiedId = $state(false);
	let copiedTimer: ReturnType<typeof setTimeout> | null = null;
	let stepDetailEl = $state<HTMLElement | undefined>(undefined);

	function selectStep(key: string) {
		selectedKey = key;
		if (typeof window !== 'undefined' && window.innerWidth < 1024) {
			queueMicrotask(() => {
				stepDetailEl?.scrollIntoView({ block: 'start', behavior: 'auto' });
			});
		}
	}

	async function copyRunId(id: string) {
		try {
			await navigator.clipboard?.writeText(id);
			copiedId = true;
			if (copiedTimer) clearTimeout(copiedTimer);
			copiedTimer = setTimeout(() => {
				copiedId = false;
			}, 1500);
		} catch {
			copiedId = false;
		}
	}

	async function act(kind: 'pause' | 'resume' | 'stop') {
		if (!run) return;
		confirming = null;
		busy = true;
		error = null;
		try {
			if (kind === 'pause') {
				const res = await core.pause(run.id);
				pausedNote = res.data.outcome === 'requested' ? 'It pauses before its next step.' : null;
			} else if (kind === 'resume') {
				pausedNote = null;
				await core.resume(run.id);
			} else {
				pausedNote = null;
				await core.stop(run.id);
			}
			await live.refresh();
		} catch (e) {
			error = e instanceof ApiRequestError ? e.message : 'That did not work. Try again.';
		} finally {
			busy = false;
		}
	}

	// Runs this run started (control:start), and the run that started it.
	let children = $state<RunSummary[]>([]);
	let parentRun = $state<RunSummary | null>(null);
	$effect(() => {
		const id = run?.id;
		const status = run?.status;
		if (!id) return;
		void status;
		void core
			.runs({ parentInstanceId: id, range: 'custom', size: 50 })
			.then((r) => (children = r.data.content))
			.catch(() => (children = []));
	});
	$effect(() => {
		const parentId = run?.parentInstanceId;
		if (!parentId || !aiSummary) {
			parentRun = null;
			return;
		}
		void core
			.run(parentId)
			.then((r) => (parentRun = r.data))
			.catch(() => (parentRun = null));
	});
	const pendingDecisions = $derived(pendingChildDecisions(children));
	const stateEntries = $derived(run?.state ? Object.entries(run.state) : []);
	/** What the workflow returned, as fields when it returned a map. */
	const resultEntries = $derived(
		run?.outputs && typeof run.outputs === 'object' && !Array.isArray(run.outputs)
			? Object.entries(run.outputs as Record<string, unknown>)
			: []
	);
	const show = (v: unknown) =>
		v === null || v === undefined
			? '—'
			: isBlobRef(v)
				? `${v.filename || v.$runtaraBlob} (${formatBytes(v.sizeBytes)})`
				: typeof v === 'string'
					? v
					: JSON.stringify(v);
	const fieldLabel = (k: string) => (/^[a-z0-9_]+$/.test(k) ? humanise(k) : k);
	const memory = (mb: number | null) =>
		mb === null || !Number.isFinite(mb) ? '—' : `${Math.round(mb)} MB`;
	const seconds = (s: number | null) => (s === null ? '—' : duration(s * 1000));
	const json = (v: unknown) => JSON.stringify(v, null, 2);
	// A permanent error (including a permission refusal) fails the same way again:
	// Run again (with other input or permissions) is the way on.
	const runRefusal = $derived(
		run?.status === 'failed'
			? permissionRefusal(
					steps.find((s) => s.number === run.failedStep)?.error,
					run.error ?? run.statusText
				)
			: null
	);
	const permanentError = $derived(
		run
			? Boolean(runRefusal) || errorEnvelope(run.error ?? run.statusText)?.category === 'permanent'
			: false
	);
	const hasNarrowedPermissions = $derived(isNarrowedPermissions(run?.permissions));

	let connectionNames = $state<Record<string, string>>({});
	let fetchedConnectionsForRun: string | null = null;
	$effect(() => {
		const rId = run?.id ?? null;
		const perms = run?.permissions;
		if (!rId || !perms || !hasNarrowedPermissions) return;
		const ids = referencedConnectionIds(perms);
		if (ids.length === 0 || fetchedConnectionsForRun === rId) return;
		const stepConnTitles: Record<string, string> = {};
		for (const s of steps) {
			if (s.connection) stepConnTitles[s.connection.id] = s.connection.title;
		}
		const missing = ids.some((id) => !connectionNames[id] && !stepConnTitles[id]);
		if (!missing) return;
		fetchedConnectionsForRun = rId;
		void core
			.connections({ size: 200 })
			.then((res) => {
				const next: Record<string, string> = { ...connectionNames };
				for (const conn of res.data.content) {
					next[conn.id] = conn.title;
				}
				connectionNames = next;
			})
			.catch(() => {});
	});

	const permissionRows = $derived.by(() => {
		if (!run?.permissions || !hasNarrowedPermissions) return [];
		let resolveSpace: ((id: string) => string | undefined) | undefined;
		try {
			const tree = spaceTree();
			resolveSpace = (id) => tree.get(id)?.name;
		} catch {
			resolveSpace = undefined;
		}
		const stepConnTitles: Record<string, string> = {};
		for (const s of steps) {
			if (s.connection) stepConnTitles[s.connection.id] = s.connection.title;
		}
		const resolveConnection = (id: string) => stepConnTitles[id] ?? connectionNames[id];
		return describeRunPermissions(run.permissions, {
			spaceName: resolveSpace,
			connectionName: resolveConnection
		});
	});
	// A step cut short when the run was stopped did not fail: it was stopped.
	function shownStatus(step: RunStep): RunStep['status'] | 'stopped' {
		return run?.status === 'cancelled' && step.status === 'failed' && !step.error
			? 'stopped'
			: step.status;
	}
	// When it started, in the workspace's zone and saying so ("today 13:06 UTC").
	const startedWhen = $derived(
		run ? `${runWhen(run.startedAt, Date.now(), tz)}${tz ? ` ${tz}` : ''}` : ''
	);
	// The run's own error, or the workflow's error when the engine put it in the status line.
	const whyStopped = $derived(
		run ? stopReason(run.error ?? (errorEnvelope(run.statusText) ? run.statusText : null)) : null
	);
	// A step that stops the run with the workflow's own error says that error, not the engine's
	// "Output reported _error=true"; any other error is shown as the engine gave it.
	function stepErrorWords(step: RunStep): string {
		const own = errorEnvelope(typeof step.error === 'string' ? step.error : null);
		if (own) return envelopeWords(own);
		const runs = run ? errorEnvelope(run.error ?? run.statusText) : null;
		if (runs && (runs.stepId === step.stepId || /_error=true/.test(String(step.error))))
			return envelopeWords(runs);
		return typeof step.error === 'string' ? step.error : json(step.error);
	}
	function attemptText(a: RunStep['attempts'][number], step: RunStep): string {
		const raw = a.text ?? '';
		if (a.outcome === 'failed' && /_error=true/.test(raw)) return stepErrorWords(step);
		if (errorEnvelope(raw)) return statusWords(raw);
		const words = structuredWords(raw);
		if (words) return words;
		if (isJsonText(raw)) return 'Its result was recorded as data, not a message.';
		if (raw.trim()) return raw;
		switch (a.outcome) {
			case 'running':
				return 'Running';
			case 'suspended':
				return 'Waiting';
			case 'completed':
				return 'Completed';
			case 'timed_out':
				return 'Timed out';
			case 'failed':
				return 'Failed';
			default:
				return humanise(a.outcome);
		}
	}
	function upgradeDecisionWords(dec: UpgradeDecision | undefined): string {
		if (!dec) return '—';
		if (dec.action === 'map') return `map from ${dec.from}`;
		return dec.action;
	}
	function attemptToneClass(outcome: RunStep['attempts'][number]['outcome']): string {
		if (outcome === 'completed') return 'text-ok-text';
		if (outcome === 'failed' || outcome === 'timed_out') return 'text-failed-text';
		if (outcome === 'running') return 'text-running-text';
		return 'text-waiting-text';
	}
	// The raw JSON behind an attempt's summary, offered folded away: it is diagnostic detail, not
	// something to read at a glance, and its long unbroken tokens break a phone's layout.
	function attemptRaw(a: RunStep['attempts'][number]): string | null {
		const raw = a.text ?? '';
		if (a.outcome === 'failed' && /_error=true/.test(raw)) return null;
		if (errorEnvelope(raw)) return null;
		return isJsonText(raw) ? raw : null;
	}
	function stepPermissionRefusal(step: RunStep) {
		const runs = run ? errorEnvelope(run.error ?? run.statusText) : null;
		const fallback =
			runs && (runs.stepId === step.stepId || /_error=true/.test(String(step.error)))
				? (run?.error ?? run?.statusText)
				: null;
		return permissionRefusal(step.error, fallback);
	}
</script>

{#snippet stepErrorBlock(step: RunStep)}
	{@const refusal = stepPermissionRefusal(step)}
	{#if refusal}
		<div
			class="mt-5 rounded-control border border-waiting-border bg-waiting-surface p-3.5"
			role="region"
			aria-label="Permission refusal"
			data-testid="step-permission-refusal"
			data-refusal-kind={refusal.kind}
		>
			<div class="flex flex-wrap items-center justify-between gap-2">
				<h3 class="text-micro font-semibold tracking-eyebrow text-waiting-strong">
					BLOCKED BY RUN PERMISSIONS
				</h3>
				<span class="mono text-meta text-waiting-text" data-testid="step-permission-refusal-code">
					{refusal.code}
				</span>
			</div>
			<p
				class="mt-1.5 text-support font-medium text-ink"
				data-testid="step-permission-refusal-headline"
			>
				{refusal.headline}
			</p>
			{#if refusal.detail && refusal.detail !== refusal.code}
				<p
					class="mt-1 text-support break-words whitespace-pre-wrap text-secondary"
					data-testid="step-error"
				>
					{refusal.detail}
				</p>
			{/if}
		</div>
	{:else}
		<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-failed-text">ERROR</h3>
		<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
		<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
		<pre
			tabindex="0"
			role="region"
			aria-label="Error"
			class="mt-2 max-h-55 overflow-auto rounded-control bg-failed-surface p-3 mono break-words whitespace-pre-wrap text-failed-text"
			data-testid="step-error">{stepErrorWords(step)}</pre>
	{/if}
{/snippet}

{#if live.error && !run && !(live.error instanceof ApiRequestError && live.error.status === 404)}
	<div class="mx-auto max-w-page px-4 sm:px-8">
		<LoadError what="This run" onretry={() => void live.refresh()} />
	</div>
{:else if notFound}
	<Placeholder
		title="This run does not exist."
		note="It may be older than what is kept, or the link is wrong."
	/>
{:else if run && label}
	<div
		class="mx-auto max-w-page px-4 pt-8 pb-16 sm:px-8"
		data-testid="run-detail"
		data-status={run.status}
	>
		<div class="flex flex-wrap items-start justify-between gap-6">
			<div class="min-w-0">
				<div class="flex flex-wrap items-center gap-3">
					<h1 class="page-heading">{run.workflowName}</h1>
					{#if away}
						<span class="text-support" data-testid="run-status">
							<LabelStatus kind="turned-away" />
						</span>
					{:else if waitingTurn}
						<span class="text-support" data-testid="run-status">
							<LabelStatus kind="waiting-turn" pill />
						</span>
					{:else}
						<span
							class="rounded-full border border-hairline px-2.5 py-1 text-support"
							data-testid="run-status"
						>
							<Status tone={label.tone} text={statusHead(run.statusText || label.text)} />
						</span>
					{/if}
					{#if hasNarrowedPermissions}
						<a
							href="#run-permissions"
							class="rounded-full border border-waiting-border bg-waiting-surface px-2.5 py-1 text-meta font-medium text-waiting-strong hover:bg-waiting-surface-strong"
							data-testid="run-permissions-badge"
						>
							Narrowed permissions
						</a>
					{/if}
				</div>
				<dl class="mt-3 flex flex-wrap gap-x-8 gap-y-1 text-support">
					<div class="flex gap-2">
						<dt class="text-muted">Started by</dt>
						<dd data-testid="run-started-by">
							{starterColumn(run)} · {startedWhen}
						</dd>
					</div>
					<div class="flex gap-2">
						<dt class="text-muted">Duration</dt>
						<dd class="mono">{run.durationMs === null ? '—' : duration(run.durationMs)}</dd>
					</div>
					<div class="flex gap-2">
						<dt class="text-muted">Version</dt>
						<dd class="mono">v{run.version}</dd>
					</div>
				</dl>
			</div>
			{#if waitingTurn}
				<div class="flex flex-wrap gap-2" data-testid="run-actions">
					{#if run.waitingFor?.holder}
						<Button href="/runs/{run.waitingFor.holder}" testid="see-holder">
							See the run it waits for
						</Button>
					{/if}
					{#if recordLabel}
						<Button href={recordHref(run.workflowId, recordLabel)} testid="open-record">
							Open the record
						</Button>
					{/if}
					{#if mayRun}
						<Button onclick={() => (confirming = 'stop')} disabled={busy} testid="stop">
							Stop
						</Button>
					{/if}
				</div>
			{:else if away}
				<div class="flex flex-wrap gap-2" data-testid="run-actions">
					{#if other}
						<Button href="/runs/{other.id}" testid="see-holder">
							{away.why === 'used'
								? `See the run from ${dayWords(other.startedAt, tz)}`
								: 'See the run that was working on it'}
						</Button>
					{/if}
					{#if mayRun && away.why === 'held'}
						<Button onclick={() => (confirming = 'restart')} disabled={busy} testid="start-again">
							Start it again
						</Button>
					{/if}
				</div>
			{:else if actions}
				<div class="flex flex-wrap gap-2" data-testid="run-actions">
					{#if actions.answer && run.decisionId}
						<Button
							variant={mayRun ? 'primary' : 'secondary'}
							href="/waiting?d={run.decisionId}"
							testid={mayRun ? 'answer' : 'see-question'}
						>
							{mayRun ? 'Answer it' : 'See the question'}
						</Button>
					{/if}
					{#if mayRun}
						{#if actions.retry && !permanentError}
							<Button
								variant="primary"
								onclick={() => (confirming = 'retry')}
								disabled={busy}
								testid="retry"
							>
								Retry from step {run.failedStep}
							</Button>
						{/if}
						{#if actions.resume}
							<Button
								variant="primary"
								onclick={() => act('resume')}
								disabled={busy}
								testid="resume"
							>
								Resume
							</Button>
						{/if}
						{#if canUpgradeRun && liveWorkflowVersion !== null}
							<Button onclick={() => (upgradeOpen = true)} disabled={busy} testid="upgrade-run-btn">
								Upgrade to v{liveWorkflowVersion}…
							</Button>
						{/if}
						{#if actions.pause}
							<Button onclick={() => (confirming = 'pause')} disabled={busy} testid="pause">
								Pause
							</Button>
						{/if}
						{#if actions.stop}
							<Button onclick={() => (confirming = 'stop')} disabled={busy} testid="stop">
								Stop
							</Button>
						{/if}
						{#if actions.runAgain}
							<Button onclick={() => (confirming = 'again')} disabled={busy} testid="run-again">
								Run again from the start
							</Button>
						{/if}
					{/if}
					{#if actions.openWorkflow}
						<Button href="/workflows/{run.workflowId}">Open the workflow</Button>
					{/if}
				</div>
			{/if}
		</div>
		{#if pausedNote && (run.status === 'running' || run.status === 'retrying' || run.status === 'suspended')}
			<p class="mt-3 text-support text-muted" role="status" data-testid="pause-requested">
				{pausedNote}
			</p>
		{/if}
		{#if explain}
			<p
				class="mt-5 text-body {explain.tone === 'ok' ? 'text-ok-text' : 'text-secondary'}"
				data-testid="run-explanation"
			>
				{#if explain.tone === 'ok'}<span
						class="mr-1.5 inline-block size-1.75 rounded-full bg-ok align-middle"
						aria-hidden="true"
					></span>{/if}{explain.text}
			</p>
		{/if}
		{#if error}<p class="mt-3 text-support text-failed-text" role="alert">{error}</p>{/if}

		{#if aiSummary}
			<AiRunSummaryCard
				summary={aiSummary}
				parentInstanceId={run.parentInstanceId ?? null}
				{parentRun}
				childCount={children.length}
				{pendingDecisions}
			/>
		{/if}

		<div class="mt-6 grid grid-cols-1 gap-6 lg:grid-cols-split">
			<RunStepList
				{steps}
				selectedKey={activeSelectedKey}
				{bars}
				{run}
				{children}
				{tz}
				onSelect={selectStep}
				onLoadScope={loadScope}
			/>

			{#if selected}
				{@const selectedStatus = shownStatus(selected)}
				{@const selectedStatusLabel = stepStatusWords(selectedStatus)}
				{@const selectedHeading =
					selectedAi && selected.stepId === 'turn' && selected.scopeId
						? `Turn ${(selected.iterationIndex ?? parseScopeIterationIndex(selected.scopeId) ?? 0) + 1}`
						: stepTitle(selected)}
				<section
					bind:this={stepDetailEl}
					class="min-w-0 scroll-mt-4 rounded-container border border-hairline p-5"
					aria-label="Selected step"
					data-testid="step-detail"
				>
					<div class="flex flex-wrap items-center justify-between gap-2 text-support text-muted">
						<div>
							Step {selected.number} · {selected.kindLabel}{#if selectedAi?.capabilityLabel}
								· {selectedAi.capabilityLabel}{/if}{#if selected.scopeId}
								· <span class="mono text-meta">{selected.scopeId}</span>{/if}
						</div>
						<div class="mono text-meta tabular-nums">
							{selectedStatusLabel.text}{#if selected.durationMs !== null}
								· {duration(selected.durationMs)}{/if}
						</div>
					</div>
					<h2 class="mt-1 text-title font-semibold">{selectedHeading}</h2>
					{#if selected.attempts.length}
						<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">ATTEMPTS</h3>
						<ol class="mt-2 text-support" data-testid="attempts">
							{#each selected.attempts as a, i (i)}
								{@const text = attemptText(a, selected)}
								<li class="flex gap-3 border-t border-row py-1.5 first:border-t-0">
									<span class="shrink-0 mono text-muted">{clockSeconds(a.at, tz)}</span>
									{#if a.attempt !== undefined && a.attempt !== null}
										<span class="shrink-0 mono text-meta text-muted" data-testid="attempt-number">
											#{a.attempt}
										</span>
									{/if}
									<div class="min-w-0 flex-1">
										<p class="break-words {attemptToneClass(a.outcome)}">
											{text}
										</p>
										{#if a.error && a.error.trim() && a.error !== text}
											<p
												class="mt-0.5 mono text-meta break-words text-failed-text"
												data-testid="attempt-error"
											>
												{a.error}
											</p>
										{/if}
										{#if attemptRaw(a)}
											<details class="mt-1">
												<summary class="cursor-pointer text-meta text-muted">
													What it recorded
												</summary>
												<pre
													class="mt-1 max-h-40 overflow-auto rounded-control bg-tint p-2 mono text-meta break-all whitespace-pre-wrap">{a.text}</pre>
											</details>
										{/if}
									</div>
								</li>
							{/each}
						</ol>
					{/if}
					{#if selectedAi}
						<AiStepInspector
							step={selected}
							ai={selectedAi}
							allSteps={steps}
							{children}
							{stream}
							shownStatus={selectedStatus}
							finalResponse={aiSummary?.response ?? null}
							finalTurnNumber={aiSummary?.turns ?? null}
							errorBlock={stepErrorBlock}
						/>
					{:else}
						{#if selected.decision}
							<div
								class="mt-5 rounded-control border border-hairline bg-tint p-3.5 text-support"
								data-testid="step-decision"
							>
								<div class="flex flex-wrap items-center justify-between gap-2">
									<h3 class="text-micro font-semibold tracking-eyebrow text-muted">DECISION</h3>
									<span class="text-meta text-muted capitalize">{selected.decision.status}</span>
								</div>
								{#if selected.decision.answeredByName || selected.decision.answeredBy || selected.decision.acceptedAt}
									<p class="mt-1.5 text-support text-secondary">
										Answered{#if selected.decision.answeredByName || selected.decision.answeredBy}
											by <strong class="font-medium text-ink">
												{selected.decision.answeredByName || selected.decision.answeredBy}
											</strong>{/if}{#if selected.decision.acceptedAt}
											· {ago(selected.decision.acceptedAt)}{/if}
									</p>
								{/if}
								{#if selected.decision.note}
									<p
										class="mt-2 rounded-control border border-hairline bg-white px-3 py-2 text-support whitespace-pre-wrap text-ink"
										data-testid="step-decision-note"
									>
										{selected.decision.note}
									</p>
								{/if}
							</div>
						{/if}
						{#if selected.stepType === 'Log' && logStepView(selected)}
							{@const logEntry = logStepView(selected)!}
							<div
								class="mt-5 rounded-control border border-hairline bg-tint p-3.5 text-support"
								data-testid="step-log-output"
							>
								<div class="flex items-center gap-2">
									<h3 class="text-micro font-semibold tracking-eyebrow text-muted">LOG</h3>
									<span
										class="rounded border border-hairline bg-white px-1.5 py-0.5 text-micro font-semibold text-secondary uppercase"
									>
										{logEntry.level}
									</span>
								</div>
								<p class="mt-2 break-words whitespace-pre-wrap text-ink">{logEntry.message}</p>
								{#if logEntry.context !== undefined}
									<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
									<pre
										tabindex="0"
										role="region"
										aria-label="Log context"
										class="mt-2 max-h-40 overflow-auto rounded-control bg-white p-2.5 mono text-meta">{json(
											logEntry.context
										)}</pre>
								{/if}
							</div>
						{:else}
							{#if !(selected.stepType === 'Error' && (stepInputs(selected) === null || stepInputs(selected) === undefined))}
								<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">INPUT</h3>
								<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
								<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
								<pre
									tabindex="0"
									role="region"
									aria-label="Input"
									class="mt-2 max-h-55 overflow-auto rounded-control bg-tint p-3 mono">{stepInputs(
										selected
									) === null || stepInputs(selected) === undefined
										? '—'
										: json(stepInputs(selected))}</pre>
							{/if}
							{#if shownStatus(selected) === 'failed'}
								{@render stepErrorBlock(selected)}
							{:else}
								<h3 class="mt-5 text-micro font-semibold tracking-eyebrow text-muted">OUTPUT</h3>
								<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
								<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
								<pre
									tabindex="0"
									role="region"
									aria-label="Output"
									class="mt-2 max-h-55 overflow-auto rounded-control bg-tint p-3 mono">{stepOutputs(
										selected
									) === null || stepOutputs(selected) === undefined
										? '—'
										: json(stepOutputs(selected))}</pre>
							{/if}
						{/if}
					{/if}
					{#if !selectedAi && selected.connection}
						<p class="mt-4 text-support text-secondary">
							Called through <strong class="font-semibold text-ink">
								{selected.connection.title}
							</strong> · the key stayed sealed
						</p>
					{/if}
					<BlobPreviewList blobs={selectedInputBlobs} heading="INPUT FILES" />
					<BlobPreviewList blobs={selectedOutputBlobs} heading="OUTPUT FILES" />
				</section>
			{/if}
		</div>

		<div class="mt-6 grid grid-cols-1 gap-6 lg:grid-cols-split">
			<section
				class="rounded-container border border-hairline p-5"
				aria-labelledby="run-details"
				data-testid="run-details"
			>
				<h2 id="run-details" class="text-micro font-semibold tracking-eyebrow text-muted">
					DETAILS
				</h2>
				<dl
					class="mt-3 grid grid-cols-kv gap-x-4 gap-y-1.5 text-support [&>dd]:min-w-0 [&>dd]:break-words"
				>
					<dt class="text-muted">Run</dt>
					<dd class="flex items-center gap-2">
						<span class="mono">{run.id}</span>
						<button
							type="button"
							class="inline-flex min-h-7 items-center px-1 text-meta text-link hover:text-link-hover"
							onclick={() => void copyRunId(run.id)}
							data-testid="copy-run-id"
						>
							{copiedId ? 'Copied' : 'Copy'}
						</button>
					</dd>
					{#if recordLabel}<dt class="text-muted" title="The record's key">Label</dt>
						<dd>
							<a
								class="inline-flex min-h-7 items-center mono link"
								href={recordHref(run.workflowId, recordLabel)}
								data-testid="run-label"
							>
								{recordLabel}
							</a>
						</dd>{/if}
					{#if waitingTurn}
						<dt class="text-muted">Waiting for</dt>
						<dd data-testid="waiting-for">
							{other ? holderWords(other, tz) : 'Another run with this label'}
						</dd>
						<dt class="text-muted">Ahead of it</dt>
						<dd data-testid="ahead-of-it">
							{ahead === 0
								? 'No one. It is next.'
								: `${ahead === 1 ? '1 run' : `${ahead} runs`}${aheadFrom ? `, from ${whenWords(aheadFrom, tz)}` : ''}`}
						</dd>
						<dt class="text-muted">Now</dt>
						<dd data-testid="wait-reason">Waiting its turn</dd>
					{/if}
					{#if away}<dt class="text-muted">Ended</dt>
						<dd data-testid="end-reason">{turnedAwayEnded(away)}</dd>{/if}
					{#if run.parentInstanceId}
						<dt class="text-muted">Started by run</dt>
						<dd>
							<a
								class="inline-flex min-h-7 items-center mono link"
								href="/runs/{run.parentInstanceId}"
								data-testid="parent-run"
							>
								{run.parentInstanceId}
							</a>
						</dd>
					{/if}
					{#if !away && endReason(run.terminationType, run.status)}<dt class="text-muted">Ended</dt>
						<dd data-testid="end-reason">{endReason(run.terminationType, run.status)}</dd>{/if}
					{#if !away && whyStopped}<dt class="text-muted">Why it stopped</dt>
						<dd data-testid="stop-reason">{whyStopped}</dd>{/if}
					{#if !away && !waitingTurn && waitReason(run.suspensionReason)}<dt class="text-muted">
							Now
						</dt>
						<dd data-testid="wait-reason">{waitReason(run.suspensionReason)}</dd>{/if}
					<dt class="text-muted">Waited to start</dt>
					<dd class="mono">{seconds(run.queueDurationSeconds)}</dd>
					<dt class="text-muted">Peak memory</dt>
					<dd class="mono">{memory(run.maxMemoryMb)}</dd>
				</dl>
				<BlobPreviewList blobs={runInputBlobs} heading="INPUT FILES" />
			</section>

			{#if run.upgrades?.length}
				<section
					class="rounded-container border border-hairline p-5"
					aria-labelledby="run-upgrades-heading"
					data-testid="run-upgrades"
				>
					<h2
						id="run-upgrades-heading"
						class="text-micro font-semibold tracking-eyebrow text-muted"
					>
						UPGRADES ({run.upgrades.length})
					</h2>
					<ol class="mt-3 divide-y divide-row text-support">
						{#each run.upgrades as u, idx (`${u.at}-${idx}`)}
							{@const decEntries = Object.entries(u.decisions ?? {})}
							<li class="py-2.5 first:pt-0 last:pb-0" data-testid="run-upgrade-item">
								<div class="flex flex-wrap items-baseline justify-between gap-2">
									<span class="mono font-medium text-ink">
										{u.fromImageName} → {u.toImageName}
									</span>
									<span class="text-meta text-muted" title={clockSeconds(u.at, tz)}>
										{whenWords(u.at, tz)}
									</span>
								</div>
								<div
									class="mt-1 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-meta text-secondary"
								>
									<span>
										By {u.askedBy ? (personName(u.askedBy) ?? u.askedBy) : 'Automatic'}
									</span>
									<span>·</span>
									<span>
										{decEntries.length === 0
											? 'No step decisions'
											: plural(decEntries.length, 'decision')}
									</span>
								</div>
								{#if decEntries.length > 0}
									<ul class="mt-1.5 flex flex-wrap gap-1.5 text-2xs">
										{#each decEntries as [stepKey, dec] (stepKey)}
											<li
												class="rounded border border-hairline bg-tint px-2 py-0.5 mono text-secondary"
											>
												{stepKey}: {upgradeDecisionWords(dec)}
											</li>
										{/each}
									</ul>
								{/if}
							</li>
						{/each}
					</ol>
				</section>
			{/if}

			{#if hasNarrowedPermissions && run.permissions}
				<section
					id="run-permissions"
					class="rounded-container border border-hairline p-5"
					aria-labelledby="run-permissions-heading"
					data-testid="run-permissions"
				>
					<h2
						id="run-permissions-heading"
						class="text-micro font-semibold tracking-eyebrow text-muted"
					>
						PERMISSIONS
						<span class="ml-2 font-normal tracking-normal text-waiting-text normal-case">
							narrowed for this run
						</span>
					</h2>
					<dl
						class="mt-3 grid grid-cols-kv gap-x-4 gap-y-2 text-support [&>dd]:min-w-0 [&>dd]:break-words"
					>
						{#each permissionRows as row (row.key)}
							<dt class="text-muted">{row.label}</dt>
							<dd
								data-testid="run-permission-{row.key}"
								data-narrowed={row.narrowed ? 'true' : 'false'}
							>
								<span class={row.narrowed ? 'font-medium text-ink' : 'text-secondary'}>
									{row.summary}
								</span>
								{#if row.details?.length}
									<ul class="mt-1 space-y-0.5 text-meta text-secondary">
										{#each row.details as line, idx (idx)}
											<li>{line}</li>
										{/each}
									</ul>
								{/if}
							</dd>
						{/each}
					</dl>
					<details class="mt-4 text-support">
						<summary
							class="inline-flex min-h-7 cursor-pointer items-center text-meta text-muted hover:text-ink"
						>
							Raw permissions JSON
						</summary>
						<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
						<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
						<pre
							tabindex="0"
							role="region"
							aria-label="Raw permissions JSON"
							class="mt-2 max-h-55 overflow-auto rounded-control bg-tint p-3 mono"
							data-testid="run-permissions-json">{json(run.permissions)}</pre>
					</details>
				</section>
			{/if}

			{#if run.outputs !== undefined && run.outputs !== null}
				{#if evalSummary}
					<div class="lg:col-span-2" data-testid="run-result">
						<EvalResultsView {run} {evalSummary} timeZone={tz} />
					</div>
				{:else}
					<section
						class="rounded-container border border-hairline p-5"
						aria-labelledby="run-result"
						data-testid="run-result"
					>
						<h2 id="run-result" class="text-micro font-semibold tracking-eyebrow text-muted">
							RESULT{#if run.usedVersion}<span class="ml-2 font-normal tracking-normal normal-case">
									version {run.usedVersion}
								</span>{/if}
						</h2>
						{#if aiSummary?.hasAgentOutput && resultEntries.length}
							{#if aiSummary.response !== null && aiSummary.response !== undefined}
								<div class="mt-3 rounded-control bg-tint p-3.5 text-support text-ink">
									<div class="text-2xs font-semibold tracking-eyebrow text-muted">RESPONSE</div>
									{#if typeof aiSummary.response === 'string'}
										<p class="mt-1.5 leading-relaxed break-words whitespace-pre-wrap">
											{aiSummary.response}
										</p>
									{:else}
										<pre class="mt-1.5 max-h-55 overflow-auto mono text-meta">{json(
												aiSummary.response
											)}</pre>
									{/if}
								</div>
							{/if}
							<dl class="mt-3 grid grid-cols-kv gap-x-4 gap-y-1.5 text-support">
								<dt class="text-muted">Iterations</dt>
								<dd class="mono">{aiSummary.turns}</dd>
								<dt class="text-muted">Memory saved</dt>
								<dd>{aiSummary.memorySaved ? 'Yes' : 'No'}</dd>
								{#if aiSummary.stopReasonInfo}
									<dt class="text-muted">Stop reason</dt>
									<dd>
										<Status
											tone={aiSummary.stopReasonInfo.tone}
											text={aiSummary.stopReasonInfo.label}
										/>
										<span class="ml-1.5 mono text-meta text-muted">
											{aiSummary.stopReasonInfo.raw}
										</span>
									</dd>
								{/if}
							</dl>
						{:else if resultEntries.length}
							<dl class="mt-3 grid grid-cols-kv gap-x-4 gap-y-1.5 text-support">
								{#each resultEntries as [k, v] (k)}<dt class="text-muted">{fieldLabel(k)}</dt>
									<dd class="break-words">{show(v)}</dd>{/each}
							</dl>
						{:else}
							<pre
								class="mt-3 max-h-55 overflow-auto rounded-control bg-tint p-3 mono text-support">{json(
									run.outputs
								)}</pre>
						{/if}
						<BlobPreviewList blobs={runOutputBlobs} heading="OUTPUT FILES" />
					</section>
				{/if}
			{/if}

			<section
				class="rounded-container border border-hairline p-5"
				aria-labelledby="run-state"
				data-testid="run-state"
			>
				<h2 id="run-state" class="text-micro font-semibold tracking-eyebrow text-muted">
					STATE{#if run.stateUpdatedAt}<span class="ml-2 font-normal tracking-normal normal-case">
							updated {ago(run.stateUpdatedAt)}
						</span>{/if}
				</h2>
				{#if stateEntries.length}
					<dl class="mt-3 grid grid-cols-kv gap-x-4 gap-y-1.5 text-support">
						{#each stateEntries as [k, v] (k)}<dt class="text-muted">{fieldLabel(k)}</dt>
							<dd class="break-words">{show(v)}</dd>{/each}
					</dl>
				{:else}
					<p class="mt-3 text-support text-muted">This run has published no state.</p>
				{/if}
			</section>

			<ChildRunsSection {children} />

			{#if run.guestOutput}
				<section
					class="rounded-container border border-hairline p-5 lg:col-span-2"
					aria-labelledby="run-log"
				>
					<details data-testid="run-log">
						<summary
							id="run-log"
							class="inline-flex min-h-7 cursor-pointer items-center text-micro font-semibold tracking-eyebrow text-muted"
						>
							WHAT THE RUN PRINTED
						</summary>
						<!-- Scrollable content must be reachable by keyboard (WCAG scrollable-region-focusable). -->
						<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
						<pre
							tabindex="0"
							role="region"
							aria-label="What the run printed"
							class="mt-3 max-h-65 overflow-auto rounded-control bg-tint p-3 mono">{run.guestOutput}</pre>
					</details>
				</section>
			{/if}
		</div>
	</div>

	<Dialog
		open={confirming !== null}
		onclose={() => (confirming = null)}
		title={confirming === 'pause'
			? 'Pause this run?'
			: confirming === 'stop'
				? 'Stop this run?'
				: confirming === 'retry'
					? `Retry from step ${run.failedStep}?`
					: confirming === 'restart'
						? 'Start it again?'
						: 'Run again from the start?'}
	>
		<p class="mt-3 text-body text-secondary" data-testid="confirm-text">
			{#if confirming === 'pause'}
				It stops before its next step and keeps everything it has done. Resume carries on from
				there.
			{:else if confirming === 'stop' && waitingTurn}
				It leaves the line for {recordLabel} and never starts. The runs behind it move up.
			{:else if confirming === 'stop'}
				Steps that already ran are not undone, and a stopped run cannot be resumed.
			{:else if confirming === 'restart'}
				A new run starts with the same data, for {recordLabel}. If {recordLabel} is still in use, it is
				turned away again.
			{:else if confirming === 'retry'}
				Step {run.failedStep} and the steps after it run again, using the data the run already has. Steps
				before it are not run again. Anything those steps send, write or pay for can happen a second time.
			{:else}
				Every step runs again, including steps that send messages, write to other apps or move
				money. The new run starts with the same data.
			{/if}
		</p>
		<div class="mt-6 flex justify-end gap-2">
			<Button variant="text" onclick={() => (confirming = null)}>Cancel</Button>
			{#if confirming === 'pause'}
				<Button variant="primary" onclick={() => act('pause')} testid="confirm">Pause</Button>
			{:else if confirming === 'stop'}
				<Button variant="danger" onclick={() => act('stop')} testid="confirm">Stop the run</Button>
			{:else if confirming === 'restart'}
				<Button variant="primary" onclick={again} testid="confirm">Start it again</Button>
			{:else if confirming === 'retry'}
				<Button variant="primary" onclick={retry} testid="confirm">Retry it</Button>
			{:else}
				<Button variant="primary" onclick={again} testid="confirm">Run it again</Button>
			{/if}
		</div>
	</Dialog>

	{#if canUpgradeRun && liveWorkflowVersion !== null}
		<UpgradeRunDialog
			bind:open={upgradeOpen}
			runId={run.id}
			currentVersion={runEffectiveVersion}
			targetVersion={liveWorkflowVersion}
			workflowName={run.workflowName}
			onupgraded={() => void live.refresh()}
		/>
	{/if}
{/if}
