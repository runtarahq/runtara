<script lang="ts">
	import ChevronDown from '@lucide/svelte/icons/chevron-down';
	import { hasContext, tick, untrack, type Snippet } from 'svelte';
	import { beforeNavigate, goto } from '$app/navigation';
	import { core } from '#lib/api/client.js';
	import type { RunPermissions, RunStep, RunSummary } from '#lib/api/types.js';
	import DryRunDialog from '#lib/blobs/DryRunDialog.svelte';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import Segmented from '#lib/ui/Segmented.svelte';
	import Status from '#lib/ui/Status.svelte';
	import StudioCanvas from './canvas/StudioCanvas.svelte';
	import LispCodePane from './code/LispCodePane.svelte';
	import HelpersDrawer from './inspector/HelpersDrawer.svelte';
	import NodeContextMenu from './inspector/NodeContextMenu.svelte';
	import StepPickerDialog from './inspector/StepPickerDialog.svelte';
	import StudioInspector from './inspector/StudioInspector.svelte';
	import { seedWorkflowSampleData } from './inspector/inspector-helpers';
	import ReplDrawer from './repl/ReplDrawer.svelte';
	import { ReplSessionState } from './repl/repl.svelte';
	import { RunOverlayController } from './repl/run-overlay.svelte';
	import { can, session } from '#lib/app/session.svelte.js';
	import { changeCountWords } from './draft-diff';
	import { applySourceSpanEdit, diagnosticHeadline, quickFixFor } from './diagnostic-words';
	import HorizonDrawer from './horizon/HorizonDrawer.svelte';
	import { indexHorizonByStep } from './horizon/horizon-words';
	import PublishDialog from './PublishDialog.svelte';
	import DuplicateWorkflowDialog from '#lib/items/DuplicateWorkflowDialog.svelte';
	import UpgradeParkedRunsDialog from '#lib/items/UpgradeParkedRunsDialog.svelte';
	import {
		createStudioStore,
		LispStudioState,
		STUDIO_CONTEXT_KEY,
		type StudioViewMode
	} from './studio.svelte';
	import StudioToolbar from './StudioToolbar.svelte';
	import type { SchemaField } from '#lib/api/types.js';
	import { effectiveStudioMode, spaceTree } from '#lib/app/app.svelte.js';
	import {
		focusFirstProblem,
		loadConnectionOptions,
		usesConnections,
		type ConnectionOption
	} from '#lib/run/connection-options.js';
	import { checkInputs, draftOf, isNeeded, payloadOf, type Drafts } from '#lib/run/run-inputs.js';
	import RunInputsForm from '#lib/run/RunInputsForm.svelte';
	import RunPermissionsEditor from '#lib/run/RunPermissionsEditor.svelte';
	import { readStudioView, writeStudioView } from './view-pref';
	import { readRunStep, runName, runReach, runStatusWords, runTook } from './run-words';
	import { cardName } from './canvas/card-words';
	import { runLabelFromDraft, testRunLabel } from './inspector/records-words';
	import './studio-workspace.css';
	import type {
		CollapsedBindingSummary,
		DiagnosticView,
		InsertAnchor,
		LayoutSidecar,
		SourceSpanView,
		UiEdit,
		Viewport
	} from './types';

	let {
		store,
		initialSource,
		initialSidecar = null,
		workflowId,
		initialViewMode,
		initialShowBindings = true,
		readonly = false,
		runId = null,
		runSteps = null,
		onExitRun,
		onSelectRun,
		onTestStepInRepl,
		onReplayFromStepInRepl,
		bottomDrawer,
		toolbarExtra
	}: {
		store?: LispStudioState;
		initialSource?: string;
		initialSidecar?: LayoutSidecar | null;
		workflowId?: string;
		/** Overrides the person's remembered view (default Flow). */
		initialViewMode?: StudioViewMode;
		initialShowBindings?: boolean;
		readonly?: boolean;
		runId?: string | null;
		runSteps?: Record<string, RunStep> | Map<string, RunStep> | null;
		/** Leaving A run for Steps. */
		onExitRun?: () => void;
		/** A run was picked in A run (the route keeps it in ?run=). */
		onSelectRun?: (runId: string) => void;
		onTestStepInRepl?: (nodeId: string) => void;
		onReplayFromStepInRepl?: (nodeId: string, runtimeStepId?: string) => void;
		bottomDrawer?: Snippet;
		toolbarExtra?: Snippet;
	} = $props();

	const propStore = untrack(() => store);
	const ownedStore = propStore ? null : new LispStudioState();
	if (ownedStore) {
		createStudioStore(ownedStore);
	} else if (propStore && !hasContext(STUDIO_CONTEXT_KEY)) {
		createStudioStore(propStore);
	}
	const activeStore: LispStudioState = $derived(store ?? ownedStore!);

	const replSession = new ReplSessionState();
	const runOverlay = new RunOverlayController();
	let lastPropRunId: string | null | undefined = undefined;
	let dismissedPropRunId = $state<string | null>(null);

	$effect(() => {
		return () => {
			runOverlay.destroy();
		};
	});

	// The draft saves itself after edits; a read-only view never writes.
	$effect(() => {
		activeStore.autosaveEnabled = !readonly;
	});
	// Leaving the editor saves what is still waiting to be saved.
	$effect(() => {
		const s = activeStore;
		return () => {
			if (s.autosavePending) void s.saveNow();
		};
	});

	let initSignature = '';
	$effect(() => {
		const sig = `${Boolean(store)}::${workflowId ?? ''}::${initialSource !== undefined ? 'src' : 'none'}`;
		if (sig === initSignature) return;
		initSignature = sig;

		activeStore.viewMode =
			initialViewMode ?? readStudioView(session.me?.user_id) ?? effectiveStudioMode();
		if (activeStore.showBindings !== initialShowBindings) {
			activeStore.showBindings = initialShowBindings;
		}
		if (!store) {
			const restorePropRun = () => {
				const prop = runId?.trim() || null;
				if (prop && dismissedPropRunId !== prop) {
					activeStore.activeRunId = prop;
				}
			};
			if (initialSource !== undefined) {
				void activeStore.initFromSource(initialSource, initialSidecar).then(restorePropRun);
			} else if (workflowId) {
				void activeStore.load(workflowId).then(restorePropRun);
			}
		}
	});

	$effect(() => {
		const nextProp = runId?.trim() || null;
		if (nextProp !== lastPropRunId) {
			lastPropRunId = nextProp;
			dismissedPropRunId = null;
			if (nextProp !== null) {
				activeStore.activeRunId = nextProp;
			} else if (activeStore.activeRunId !== null) {
				activeStore.activeRunId = null;
			}
		}
	});

	const activeOverlayRunId = $derived(
		activeStore.activeRunId ?? (runId && runId !== dismissedPropRunId ? runId : null)
	);
	$effect(() => {
		runOverlay.setRunId(activeOverlayRunId);
	});

	let splitPercent = $state(54);
	let splitContainerEl = $state<HTMLDivElement | undefined>(undefined);
	let draggingSplit = $state(false);

	let codePaneRef = $state<{
		focusSpan: (span: SourceSpanView, nodeId?: string) => void;
	} | null>(null);

	let helpersOpen = $state(false);
	// Duplicate… in ⋯ (SYN-980): only for a stored workflow, and only for someone who may create one.
	let duplicateOpen = $state(false);
	const canDuplicate = $derived(Boolean(activeStore.workflowId) && can('workflow:create'));
	let stepPickerOpen = $state(false);
	let stepPickerAnchor = $state<InsertAnchor | null>(null);
	/** Viewport point of the clicked "+": the picker opens beside it. */
	let stepPickerAt = $state<{ x: number; y: number } | null>(null);
	let publishOpen = $state(false);
	let parkedRunsCount = $state<number | null>(null);
	let upgradeParkedOpen = $state(false);
	let upgradeTargetVersion = $state<number | null>(null);
	let discardOpen = $state(false);
	let discardError = $state<string | null>(null);
	let problemsOpen = $state(false);
	let horizonOpen = $state(false);

	// Keep typed lexical scope synchronized with the selected node.
	$effect(() => {
		const nodeId = activeStore.selectedNodeId;
		void activeStore.sourceSeq;
		void activeStore.refreshSelectedScope(nodeId);
	});

	// Refresh HorizonPlan whenever the Snapshots drawer or canvas weights overlay is open.
	$effect(() => {
		const needsHorizon = horizonOpen || activeStore.showSnapshotWeights;
		void activeStore.sourceSeq;
		if (!needsHorizon) return;
		const timer = setTimeout(() => {
			void activeStore.refreshHorizonPlan();
		}, 180);
		return () => clearTimeout(timer);
	});

	const horizonByStep = $derived(indexHorizonByStep(activeStore.horizonPlan));
	const selectedHorizonSummary = $derived.by(() => {
		const node = activeStore.selectedNode;
		if (!node) return null;
		return horizonByStep.get(node.runtimeStepId ?? node.id) ?? horizonByStep.get(node.id) ?? null;
	});

	let contextMenuOpen = $state(false);
	let contextMenuX = $state(0);
	let contextMenuY = $state(0);
	let contextMenuNodeId = $state<string | null>(null);

	let warningOpen = $state(false);
	let warningTitle = $state('');
	let warningMessage = $state('');
	let warningEdit = $state<UiEdit | null>(null);
	let warningDialogEl = $state<HTMLDialogElement | undefined>(undefined);

	let runDialogOpen = $state(false);
	let dryRunOpen = $state(false);
	// Test run's inputs: the same form as Run now (run-inputs.ts), one control per type.
	let runDrafts = $state<Drafts>({});
	let runMoreOpen = $state(false);
	let runConnections = $state<ConnectionOption[]>([]);
	// Test run's label: the record's key (16). Kept between runs, as the person typed it.
	let runLabelDraft = $state('');
	let runLabelError = $state<string | null>(null);
	let runInputErrors = $state<Record<string, string>>({});
	let runPermissions = $state<RunPermissions | null>(null);
	let runError = $state<string | null>(null);
	const canRun = $derived(can('workflow:execute'));

	let statusBanner = $state<string | null>(null);
	let updatingPublishedAgent = $state(false);
	let justPublishedAgentStale = $state(false);

	// An edit that has not been saved yet (invalid, conflicted, or failed to save) lives only here:
	// leaving would lose it, so the person is asked first.
	const unsavable = $derived(
		!readonly &&
			activeStore.dirty &&
			(activeStore.hasErrorDiagnostics ||
				activeStore.hasSyntaxError ||
				activeStore.conflict !== null ||
				activeStore.lastError !== null)
	);
	let leaveTo = $state<URL | null>(null);
	let leaving = false;
	beforeNavigate((nav) => {
		if (leaving || !nav.to || nav.type === 'leave') return;
		if (unsavable) {
			nav.cancel();
			leaveTo = nav.to.url;
			return;
		}
		if (!readonly && activeStore.dirty) {
			void activeStore.saveNow();
		}
	});
	function onBeforeUnload(e: BeforeUnloadEvent) {
		if (!unsavable && !(activeStore.dirty && !readonly)) return;
		e.preventDefault();
	}
	function leaveAnyway() {
		const to = leaveTo;
		leaveTo = null;
		if (!to) return;
		leaving = true;
		void goto(to);
	}

	const activeFlowGraph = $derived(activeStore.flowGraph ?? activeStore.lastValidFlowGraph);
	const runLabelAsk = $derived(testRunLabel(activeFlowGraph?.config));

	// Header state (spec 15, "Editing"): live, or a draft with its changes and save state.
	const liveVersion = $derived(activeStore.publishedVersion ?? activeStore.version);
	const editing = $derived(
		!readonly && (activeStore.dirty || (activeStore.isDraft && activeStore.changeCount !== 0))
	);
	const problemCount = $derived(
		activeStore.allDiagnostics.length || (activeStore.hasSyntaxError ? 1 : 0)
	);
	const errorCount = $derived(
		activeStore.allDiagnostics.filter((d) => d.severity === 'error').length ||
			(activeStore.hasSyntaxError ? 1 : 0)
	);
	const warningCount = $derived(
		activeStore.allDiagnostics.filter((d) => d.severity === 'warning').length
	);
	const compileProgressText = $derived.by(() => {
		const p = activeStore.compilationProgress;
		if (!activeStore.compiling || !p) return null;
		const stagePart = p.stage ? p.stage : p.status;
		const stepPart =
			p.stageIndex != null && p.totalStages != null && p.totalStages > 0
				? ` ${p.stageIndex}/${p.totalStages}`
				: '';
		const msgPart = p.message ? `: ${p.message}` : '';
		return `Building (${stagePart}${stepPart})${msgPart}`;
	});
	const saveState = $derived(
		activeStore.compiling && compileProgressText
			? compileProgressText
			: activeStore.publishing
				? 'Publishing…'
				: activeStore.compiling
					? 'Building…'
					: activeStore.saving
						? 'Saving…'
						: activeStore.dirty && activeStore.hasErrorDiagnostics
							? 'Not saved'
							: activeStore.justSaved && !activeStore.dirty
								? 'Saved'
								: null
	);
	const publishVersion = $derived(
		activeStore.isDraft ? activeStore.version : activeStore.version + 1
	);
	// Steps · A run (spec 15, "A run on the canvas"). A run in ?run= or one just started is A run.
	let runModeOn = $state(false);
	const inRunMode = $derived(runModeOn || activeOverlayRunId !== null);
	const effectiveRunSteps = $derived(runSteps ?? (inRunMode ? runOverlay.stepsById : null));
	const runFinished = $derived(runOverlay.runDetail?.status === 'completed');
	const currentRunReach = $derived(
		inRunMode && activeFlowGraph && effectiveRunSteps
			? runReach(activeFlowGraph, (n) => readRunStep(effectiveRunSteps, n), runFinished).nodes
			: null
	);
	const editLocked = $derived(readonly || inRunMode);
	const publishBlocked = $derived(
		editLocked ||
			!editing ||
			activeStore.publishing ||
			activeStore.hasErrorDiagnostics ||
			activeStore.conflict !== null
	);

	// This workflow's recent runs, for the run picker.
	let recentRuns = $state.raw<RunSummary[] | null>(null);
	let runsLoading = $state(false);
	let runsSeq = 0;
	let runPickerOpen = $state(false);

	async function loadRecentRuns(): Promise<RunSummary[]> {
		const wfId = activeStore.workflowId;
		if (!wfId) {
			recentRuns = [];
			return [];
		}
		const seq = ++runsSeq;
		runsLoading = true;
		try {
			const res = await core.runs({ workflowId: wfId, size: 20 });
			if (seq !== runsSeq) return recentRuns ?? [];
			recentRuns = res.data.content;
			return recentRuns;
		} catch {
			if (seq === runsSeq) recentRuns = recentRuns ?? [];
			return recentRuns ?? [];
		} finally {
			if (seq === runsSeq) runsLoading = false;
		}
	}

	// Entering A run (or opening one from a link) lists the runs once.
	$effect(() => {
		if (inRunMode && untrack(() => recentRuns === null && !runsLoading)) {
			void loadRecentRuns();
		}
	});

	/** The run on the canvas, named by who started it and when (01). */
	const selectedRunSummary = $derived.by(() => {
		if (!activeOverlayRunId) return null;
		const fromList = recentRuns?.find((r) => r.id === activeOverlayRunId) ?? null;
		const detail = runOverlay.runDetail?.id === activeOverlayRunId ? runOverlay.runDetail : null;
		return detail ?? fromList;
	});

	async function enterRunMode() {
		runModeOn = true;
		statusBanner = null;
		const list = await loadRecentRuns();
		if (!activeOverlayRunId && list.length > 0 && runModeOn) {
			selectRun(list[0].id);
		}
	}

	function leaveRunMode() {
		runModeOn = false;
		runPickerOpen = false;
		handleExitRun();
	}

	function selectRun(id: string) {
		runPickerOpen = false;
		runModeOn = true;
		activeStore.activeRunId = id;
		onSelectRun?.(id);
	}

	$effect(() => {
		replSession.syncWorkflowContext(activeFlowGraph);
	});

	function handleExitRun() {
		runModeOn = false;
		dismissedPropRunId = runId?.trim() || null;
		activeStore.activeRunId = null;
		runOverlay.clear();
		onExitRun?.();
	}

	function defaultTestStepInRepl(nodeId: string) {
		void replSession.seedFromStep({
			lispSource: activeStore.lispSource,
			flowGraph: activeFlowGraph,
			nodeId
		});
	}

	function defaultReplayFromStepInRepl(nodeId: string) {
		void replSession.seedFromStep({
			lispSource: activeStore.lispSource,
			flowGraph: activeFlowGraph,
			nodeId,
			runDetail: runOverlay.runDetail,
			runSteps: effectiveRunSteps
		});
	}

	const effectiveTestStepInRepl = $derived(
		canRun ? (onTestStepInRepl ?? defaultTestStepInRepl) : undefined
	);
	const effectiveReplayFromStepInRepl = $derived(
		canRun ? (onReplayFromStepInRepl ?? defaultReplayFromStepInRepl) : undefined
	);
	const contextMenuNode = $derived(
		contextMenuNodeId && activeFlowGraph
			? (activeFlowGraph.nodes.find((n) => n.id === contextMenuNodeId) ?? null)
			: null
	);

	$effect(() => {
		if (!warningDialogEl) return;
		if (warningOpen && !warningDialogEl.open) warningDialogEl.showModal();
		if (!warningOpen && warningDialogEl.open) warningDialogEl.close();
	});

	function handleSelectNode(nodeId: string | null) {
		activeStore.selectedNodeId = nodeId;
	}

	function handleCursorNodeSelect(nodeId: string | null) {
		activeStore.selectedNodeId = nodeId;
	}

	function handleOpenStepPicker(anchor: InsertAnchor, at?: { x: number; y: number }) {
		if (editLocked) return;
		stepPickerAnchor = anchor;
		stepPickerAt = at ?? null;
		stepPickerOpen = true;
	}

	function handleNodeContextMenu(nodeId: string, event: MouseEvent) {
		// Read-only or A run on the canvas: no step menu.
		if (editLocked) return;
		contextMenuX = event.clientX;
		contextMenuY = event.clientY;
		contextMenuNodeId = nodeId;
		contextMenuOpen = true;
	}

	function handleRequestConfirmWarning(title: string, message: string, edit: UiEdit) {
		warningTitle = title;
		warningMessage = message;
		warningEdit = edit;
		warningOpen = true;
	}

	async function handleConfirmWarning() {
		const edit = warningEdit;
		warningOpen = false;
		warningEdit = null;
		if (edit && !readonly) {
			await activeStore.applyEdit(edit);
		}
	}

	async function jumpToDiagnostic(diag: DiagnosticView) {
		problemsOpen = false;
		if (diag.nodeId) {
			activeStore.selectedNodeId = diag.nodeId;
		}
		if (activeStore.viewMode === 'flow') {
			activeStore.viewMode = 'split';
			await tick();
		}
		codePaneRef?.focusSpan(diag.span, diag.nodeId);
	}

	function focusNodeOnCanvas(nodeId: string) {
		problemsOpen = false;
		activeStore.selectedNodeId = nodeId;
	}

	async function applyDiagnosticFix(diag: DiagnosticView) {
		const fix = quickFixFor(diag, activeStore.flowGraph, activeStore.lispSource);
		if (!fix) return;
		problemsOpen = false;
		if (fix.sourceEdit && !editLocked) {
			const nextSource = applySourceSpanEdit(activeStore.lispSource, fix.sourceEdit);
			if (nextSource !== null && nextSource !== activeStore.lispSource) {
				await activeStore.setSource(nextSource);
			}
			if (diag.nodeId) activeStore.selectedNodeId = diag.nodeId;
		} else if (fix.edit && !editLocked) {
			await activeStore.applyEdit(fix.edit);
			if (diag.nodeId) activeStore.selectedNodeId = diag.nodeId;
		} else if (fix.focusNodeId) {
			activeStore.selectedNodeId = fix.focusNodeId;
		}
	}

	async function handleOverwrite() {
		if (readonly) return;
		statusBanner = null;
		await activeStore.overwrite();
	}

	function setView(mode: StudioViewMode) {
		activeStore.viewMode = mode;
		writeStudioView(session.me?.user_id, mode);
	}

	$effect(() => {
		if (!upgradeParkedOpen) upgradeTargetVersion = null;
	});

	function openPublish() {
		if (publishBlocked) return;
		statusBanner = null;
		activeStore.lastError = null;
		parkedRunsCount = null;
		publishOpen = true;
		void activeStore.computeUpgradeDiff();
		if (canRun && activeStore.workflowId && publishVersion > 1) {
			const wfId = activeStore.workflowId;
			void core
				.runs({ workflowId: wfId, show: 'suspended', range: 'custom', size: 1 })
				.then((res) => {
					if (activeStore.workflowId === wfId && publishOpen) {
						parkedRunsCount = res.data.totalElements;
					}
				})
				.catch(() => {
					if (activeStore.workflowId === wfId) parkedRunsCount = null;
				});
		}
	}

	async function handleUpgradeParkedFromPublish(): Promise<boolean> {
		if (!canRun || publishVersion <= 1) return false;
		const target = publishVersion;
		if (activeStore.publishedVersion !== target) {
			if (readonly) return false;
			const ok = await activeStore.publish();
			if (!ok) {
				publishOpen = true;
				return false;
			}
			statusBanner = `Published v${activeStore.publishedVersion}`;
			justPublishedAgentStale = Boolean(
				activeStore.publishedAgent &&
				activeStore.publishedVersion !== null &&
				activeStore.publishedVersion > activeStore.publishedAgent.version
			);
		}
		upgradeTargetVersion = target;
		upgradeParkedOpen = true;
		return true;
	}

	async function handlePublish() {
		if (readonly) return;
		const ok = await activeStore.publish();
		if (ok) {
			publishOpen = false;
			statusBanner = `Published v${activeStore.publishedVersion}`;
			justPublishedAgentStale = Boolean(
				activeStore.publishedAgent &&
				activeStore.publishedVersion !== null &&
				activeStore.publishedVersion > activeStore.publishedAgent.version
			);
		}
	}

	async function handleUpdatePublishedAgent() {
		if (readonly || updatingPublishedAgent || !activeStore.workflowId) return;
		updatingPublishedAgent = true;
		try {
			const res = await core.publishWorkflowAgent(activeStore.workflowId);
			activeStore.publishedAgent = { slug: res.slug, version: res.version };
			justPublishedAgentStale = false;
			statusBanner = `Updated agent ${res.slug} to v${res.version}`;
		} catch (err) {
			activeStore.lastError =
				err instanceof Error && err.message ? err.message : 'Agent could not be updated.';
		} finally {
			updatingPublishedAgent = false;
		}
	}

	let prevSourceSeq = -1;
	$effect(() => {
		const seq = activeStore.sourceSeq;
		if (prevSourceSeq !== -1 && seq !== prevSourceSeq) {
			statusBanner = null;
			justPublishedAgentStale = false;
		}
		prevSourceSeq = seq;
	});

	async function handleDiscard() {
		if (readonly || editLocked || activeStore.discarding) return;
		statusBanner = null;
		discardError = null;
		const ok = await activeStore.discardDraft();
		if (ok || activeStore.conflict) {
			discardOpen = false;
		} else {
			discardError =
				activeStore.lastError ?? 'The draft could not be discarded. Try again in a moment.';
		}
	}

	async function handleValidate() {
		statusBanner = null;
		const clean = await activeStore.validate();
		if (clean) {
			statusBanner = 'Valid';
		}
	}

	async function handleForceRebuild() {
		if (editLocked || activeStore.compiling || activeStore.saving || !activeStore.workflowId)
			return;
		statusBanner = null;
		const res = await activeStore.compile({ forceRecompile: true });
		if (res && res.success !== false) {
			statusBanner = `Rebuilt v${activeStore.version}`;
		}
	}

	/** The inputs the workflow on the canvas declares, as runtara's schema fields. */
	const runInputSchema = $derived(
		(activeFlowGraph?.config.inputs ?? {}) as Record<string, SchemaField>
	);

	function handleRunClick() {
		statusBanner = null;
		const inputSchema = runInputSchema;
		runLabelError = null;
		if (Object.keys(inputSchema).length === 0 && !runLabelAsk.asks) {
			void executeWorkflowWithData({});
			return;
		}
		// Filled with each input's example, else its default: something real to try it with.
		const drafts: Drafts = {};
		for (const [k, f] of Object.entries(inputSchema))
			drafts[k] = draftOf(f, f.example ?? f.default);
		runDrafts = drafts;
		runMoreOpen = false;
		runInputErrors = {};
		runPermissions = null;
		runError = null;
		runDialogOpen = true;
		if (usesConnections(inputSchema))
			void loadConnectionOptions(spaceTree().top.id).then(
				(c) => (runConnections = c),
				() => (runConnections = [])
			);
	}

	function onRunInputEdit(path: string) {
		runError = null;
		if (!Object.keys(runInputErrors).some((k) => k === path || k.startsWith(`${path}.`))) return;
		runInputErrors = Object.fromEntries(
			Object.entries(runInputErrors).filter(([k]) => k !== path && !k.startsWith(`${path}.`))
		);
	}

	async function executeWorkflowWithData(data: Record<string, unknown>, runLabel?: string) {
		const instanceId = await activeStore.run(
			runLabel !== undefined ? { data, runLabel } : { data }
		);
		if (instanceId) {
			// The new run is on the canvas (A run), named in the picker once it is listed.
			runModeOn = true;
			onSelectRun?.(instanceId);
			void loadRecentRuns();
		}
	}

	async function handleRunDialogSubmit(e: SubmitEvent) {
		e.preventDefault();
		const labelled = runLabelFromDraft(runLabelDraft, runLabelAsk.required);
		if (labelled.error) {
			runLabelError = labelled.error;
			return;
		}
		runLabelError = null;
		runError = null;
		// Each input is checked against what the workflow says it takes, before anything is sent.
		const inputSchema = runInputSchema;
		runInputErrors = checkInputs(inputSchema, runDrafts);
		const firstBad = Object.keys(runInputErrors)[0];
		if (firstBad) {
			const top = inputSchema[firstBad.split('.')[0]];
			if (top && !isNeeded(top, inputSchema, runDrafts)) runMoreOpen = true;
			focusFirstProblem(firstBad);
			return;
		}
		// The dialog stays open, with what was typed, until the run has started.
		const instanceId = await activeStore.run({
			data: payloadOf(inputSchema, runDrafts),
			runLabel: labelled.runLabel,
			permissions: runPermissions
		});
		if (!instanceId) {
			runError = activeStore.lastError ?? 'The run could not be started.';
			return;
		}
		runDialogOpen = false;
		runModeOn = true;
		onSelectRun?.(instanceId);
		void loadRecentRuns();
	}

	function handleSplitterPointerDown(e: PointerEvent) {
		if (activeStore.viewMode !== 'split') return;
		e.preventDefault();
		draggingSplit = true;
	}

	function handleWindowPointerMove(e: PointerEvent) {
		if (!draggingSplit || !splitContainerEl) return;
		const rect = splitContainerEl.getBoundingClientRect();
		if (rect.width <= 0) return;
		const pct = ((e.clientX - rect.left) / rect.width) * 100;
		splitPercent = Math.max(25, Math.min(75, Math.round(pct)));
	}

	function handleWindowPointerUp() {
		draggingSplit = false;
	}
	function handleWindowKeyDown(e: KeyboardEvent) {
		if (
			editLocked ||
			contextMenuOpen ||
			stepPickerOpen ||
			publishOpen ||
			upgradeParkedOpen ||
			discardOpen ||
			runDialogOpen ||
			dryRunOpen ||
			warningOpen
		) {
			return;
		}
		const target = e.target as HTMLElement | null;
		if (
			target &&
			(target.tagName === 'INPUT' ||
				target.tagName === 'TEXTAREA' ||
				target.tagName === 'SELECT' ||
				target.isContentEditable ||
				target.closest('.cm-editor, dialog'))
		) {
			return;
		}
		// Global Studio Undo / Redo outside CodeMirror.
		if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'z') {
			e.preventDefault();
			if (e.shiftKey) void activeStore.redo();
			else void activeStore.undo();
			return;
		}
		const node = activeStore.selectedNode;
		if (
			!node ||
			!activeFlowGraph ||
			node.detail.kind === 'start' ||
			node.detail.kind === 'finish' ||
			node.detail.kind === 'merge'
		) {
			return;
		}
		if (e.key === 'Delete' || e.key === 'Backspace') {
			e.preventDefault();
			const edit: UiEdit = { op: 'deleteNode', nodeId: node.id };
			const consumers = Array.from(
				new Set(
					(activeFlowGraph.dataFlowEdges ?? [])
						.filter((edge) => edge.fromNodeId === node.id)
						.map((edge) => edge.toNodeId)
				)
			);
			if (consumers.length > 0) {
				const names = consumers
					.map((cid) => {
						const found = activeFlowGraph.nodes.find((n) => n.id === cid);
						return found ? cardName(found) : cid;
					})
					.join(', ');
				handleRequestConfirmWarning(
					'Later steps use this step',
					`Removing “${cardName(node)}” may break the steps that use its result: ${names}.`,
					edit
				);
			} else {
				void activeStore.applyEdit(edit);
			}
		} else if (e.altKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
			e.preventDefault();
			const direction = e.key === 'ArrowUp' ? 'up' : 'down';
			void activeStore.applyEdit({ op: 'moveBinding', nodeId: node.id, direction });
		}
	}
</script>

<svelte:window
	onpointermove={handleWindowPointerMove}
	onpointerup={handleWindowPointerUp}
	onkeydown={handleWindowKeyDown}
	onbeforeunload={onBeforeUnload}
/>

<div
	data-testid="studio-workspace"
	class="flex h-full min-h-0 w-full flex-col overflow-hidden bg-tint"
>
	<StudioToolbar
		canUndo={activeStore.canUndo}
		canRedo={activeStore.canRedo}
		{editLocked}
		onUndo={() => void activeStore.undo()}
		onRedo={() => void activeStore.redo()}
		{editing}
		discardDisabled={activeStore.publishing || activeStore.discarding || activeStore.compiling}
		onDiscard={() => {
			discardError = null;
			discardOpen = true;
		}}
		viewMode={activeStore.viewMode}
		showBindings={activeStore.showBindings}
		showNotes={activeStore.showNotes}
		showSnapshotWeights={activeStore.showSnapshotWeights}
		onViewChange={setView}
		onToggleBindings={() => void activeStore.toggleShowBindings()}
		onToggleNotes={() => activeStore.toggleNotes()}
		onToggleSnapshotWeights={() => activeStore.toggleSnapshotWeights()}
		onFormat={() => void activeStore.format()}
		onValidate={() => void handleValidate()}
		onHelpers={() => (helpersOpen = !helpersOpen)}
		onDuplicate={canDuplicate ? () => (duplicateOpen = true) : undefined}
		{canRun}
		runDisabled={activeStore.running ||
			activeStore.saving ||
			activeStore.publishing ||
			activeStore.hasErrorDiagnostics ||
			activeStore.conflict !== null}
		running={activeStore.running}
		onRun={handleRunClick}
		publishDisabled={publishBlocked}
		publishing={activeStore.publishing}
		publishTitle={activeStore.hasErrorDiagnostics && editing
			? 'Fix the problems before publishing'
			: undefined}
		onPublish={openPublish}
		extra={toolbarExtra}
	>
		{#snippet status()}
			<div
				class="flex min-w-0 flex-wrap items-center gap-x-1 text-support"
				data-testid="studio-state"
			>
				<span
					role="status"
					aria-live="polite"
					class="min-w-0 truncate"
					data-testid="studio-state-text"
				>
					{#if editing}
						<span class="font-semibold text-ink">Editing</span>
						<span class="text-secondary">
							draft of v{liveVersion}{activeStore.changeCount !== null
								? ` · ${changeCountWords(activeStore.changeCount)}`
								: ''}{saveState ? ` · ${saveState}` : ''}
						</span>
					{:else}
						<span class="font-semibold text-ink">Live</span>
						<span class="text-secondary">· v{liveVersion}{saveState ? ` · ${saveState}` : ''}</span>
					{/if}
				</span>
				{#if problemCount > 0}
					<div class="relative">
						<button
							type="button"
							data-testid="studio-problems"
							aria-expanded={problemsOpen}
							aria-haspopup="true"
							class="rounded-control px-1 font-medium {errorCount > 0
								? 'text-failed-text'
								: 'text-waiting-strong'} hover:bg-tint"
							onclick={() => (problemsOpen = !problemsOpen)}
						>
							<span class="text-secondary" aria-hidden="true">·</span>
							{`${problemCount} ${problemCount === 1 ? 'problem' : 'problems'}`}
						</button>
						{#if problemsOpen}
							<button
								type="button"
								tabindex="-1"
								class="fixed inset-0 z-40 cursor-default"
								aria-label="Close the problems"
								onclick={() => (problemsOpen = false)}
							></button>
							<div
								data-testid="studio-validation-errors"
								class="absolute top-8 left-0 z-50 flex max-h-96 w-96 max-w-screen flex-col gap-1 overflow-y-auto rounded-container border border-hairline bg-white p-1.5 text-support shadow-popover"
							>
								{#if activeStore.allDiagnostics.length === 0}
									<p class="px-2 py-1.5 text-failed-text">The code does not parse.</p>
								{:else if errorCount > 0 && warningCount > 0}
									<p class="px-2 pt-1 text-2xs font-medium text-muted">
										{errorCount}
										{errorCount === 1 ? 'error' : 'errors'} · {warningCount}
										{warningCount === 1 ? 'warning' : 'warnings'}
									</p>
								{/if}
								{#each activeStore.allDiagnostics as diag, i (`${diag.code}-${diag.span.start}-${i}`)}
									{@const fix = !editLocked
										? quickFixFor(diag, activeStore.flowGraph, activeStore.lispSource)
										: null}
									{@const relatedNodeId = diag.related?.find((r) => r.nodeId)?.nodeId ?? null}
									<div class="flex flex-col gap-1 rounded-control px-2 py-1.5 hover:bg-tint">
										<button
											type="button"
											data-diagnostic-code={diag.code}
											onclick={() => void jumpToDiagnostic(diag)}
											class="flex flex-col gap-0.5 text-left {diag.severity === 'error'
												? 'text-failed-text'
												: 'text-ink'}"
										>
											<!-- The message reads first, in full; where it is goes under it. -->
											<span class="break-words">{diagnosticHeadline(diag)}</span>
											{#if diag.hint}<span class="break-words text-secondary">
													{diag.hint}
												</span>{/if}
											<span class="mono text-meta text-secondary">
												Line {diag.span.startLine}, column {diag.span.startCol}
											</span>
										</button>
										{#if diag.nodeId || relatedNodeId || fix}
											<div class="flex flex-wrap items-center gap-2 pt-0.5 text-meta">
												{#if fix}
													<button
														type="button"
														data-testid="diagnostic-quick-fix"
														onclick={() => void applyDiagnosticFix(diag)}
														class="rounded-control border border-hairline bg-white px-2 py-0.5 font-medium text-ink hover:border-border-strong"
													>
														{fix.label}
													</button>
												{/if}
												{#if diag.nodeId}
													<button
														type="button"
														data-testid="diagnostic-select-step"
														onclick={() => focusNodeOnCanvas(diag.nodeId!)}
														class="text-link hover:text-link-hover"
													>
														Go to step
													</button>
												{/if}
												{#if relatedNodeId && relatedNodeId !== diag.nodeId}
													<button
														type="button"
														data-testid="diagnostic-select-related"
														onclick={() => focusNodeOnCanvas(relatedNodeId)}
														class="text-link hover:text-link-hover"
													>
														Show other step
													</button>
												{/if}
											</div>
										{/if}
									</div>
								{/each}
							</div>
						{/if}
					</div>
				{/if}
				{#if statusBanner}
					<span class="px-1 text-micro text-secondary" data-testid="studio-status-banner">
						· {statusBanner}
					</span>
					{#if statusBanner.startsWith('Published ') && canRun && liveVersion > 1}
						<button
							type="button"
							class="px-1 text-micro font-medium text-link hover:text-link-hover"
							onclick={() => (upgradeParkedOpen = true)}
							data-testid="studio-upgrade-parked-runs"
						>
							Upgrade parked runs →
						</button>
					{/if}
				{/if}
				{#if justPublishedAgentStale && activeStore.publishedAgent && !editLocked && can('workflow:update')}
					<span
						class="inline-flex items-center gap-1.5 rounded-control border border-waiting-border bg-waiting-surface px-2 py-0.5 text-micro text-waiting-strong"
						data-testid="studio-stale-agent-banner"
					>
						<span>
							Update agent <code class="mono">{activeStore.publishedAgent.slug}</code> to v{liveVersion}?
						</span>
						<button
							type="button"
							disabled={updatingPublishedAgent}
							class="font-medium text-link hover:text-link-hover disabled:opacity-50"
							onclick={() => void handleUpdatePublishedAgent()}
							data-testid="studio-update-agent"
						>
							{updatingPublishedAgent ? 'Updating…' : 'Update agent'}
						</button>
					</span>
				{/if}
			</div>
		{/snippet}

		{#snippet view()}
			<Segmented
				label="Show"
				options={[
					{ value: 'steps', label: 'Steps' },
					{ value: 'run', label: 'A run' }
				]}
				value={inRunMode ? 'run' : 'steps'}
				onchange={(v) => (v === 'run' ? void enterRunMode() : leaveRunMode())}
			/>

			{#if inRunMode}
				<div class="relative" data-testid="studio-run-picker">
					<button
						type="button"
						class="flex h-8 max-w-120 min-w-0 items-center gap-2 rounded-control border border-hairline bg-white px-2.5 text-support text-ink hover:bg-tint"
						aria-haspopup="listbox"
						aria-expanded={runPickerOpen}
						data-testid="studio-run-picker-button"
						onclick={() => {
							runPickerOpen = !runPickerOpen;
							// Opening the list reads it again: runs finish while the picker is closed.
							if (runPickerOpen) void loadRecentRuns();
						}}
					>
						{#if selectedRunSummary}
							{@const label = runStatusWords(selectedRunSummary.status)}
							<Status tone={label.tone} text={label.text} emphasis="medium" />
							<span class="min-w-0 truncate text-secondary">· {runName(selectedRunSummary)}</span>
						{:else if activeOverlayRunId && runOverlay.notFound}
							<span class="text-secondary">Run not found</span>
						{:else if activeOverlayRunId && runOverlay.error}
							<span class="text-failed-text">Could not load run</span>
						{:else if activeOverlayRunId}
							<span class="text-secondary">Loading the run…</span>
						{:else if runsLoading}
							<span class="text-secondary">Loading runs…</span>
						{:else if recentRuns && recentRuns.length === 0}
							<span class="text-secondary">No runs yet</span>
						{:else}
							<span class="text-secondary">Pick a run</span>
						{/if}
						<ChevronDown
							class="size-3.5 shrink-0 text-muted"
							strokeWidth={1.5}
							aria-hidden="true"
						/>
					</button>
					{#if runPickerOpen}
						<button
							type="button"
							tabindex="-1"
							class="fixed inset-0 z-40 cursor-default"
							aria-label="Close the run list"
							onclick={() => (runPickerOpen = false)}
						></button>
						<div
							class="absolute top-9 left-0 z-50 w-104 rounded-container border border-hairline bg-white p-1 shadow-popover"
						>
							{#if recentRuns && recentRuns.length > 0}
								<ul role="listbox" aria-label="Recent runs" class="max-h-90 overflow-y-auto">
									{#each recentRuns as r (r.id)}
										<!-- The run on the canvas has the latest word on its own status. -->
										{@const label = runStatusWords(
											runOverlay.runDetail?.id === r.id ? runOverlay.runDetail.status : r.status
										)}
										<li
											role="option"
											aria-selected={r.id === activeOverlayRunId}
											data-testid="studio-run-option"
											data-run-id={r.id}
											class="flex cursor-pointer items-center gap-3 rounded-control px-2.5 py-2 text-support hover:bg-tint {r.id ===
											activeOverlayRunId
												? 'bg-selected'
												: ''}"
											tabindex="0"
											onclick={() => selectRun(r.id)}
											onkeydown={(e) => {
												if (e.key === 'Enter' || e.key === ' ') {
													e.preventDefault();
													selectRun(r.id);
												}
											}}
										>
											<span class="w-24 shrink-0">
												<Status tone={label.tone} text={label.text} />
											</span>
											<span class="min-w-0 flex-1 truncate text-ink">{runName(r)}</span>
											<span class="shrink-0 text-meta text-muted tabular-nums">{runTook(r)}</span>
										</li>
									{/each}
								</ul>
							{:else}
								<p class="px-2.5 py-2 text-support text-secondary">
									{runsLoading
										? 'Loading runs…'
										: 'No runs yet. Test run starts one and shows it here.'}
								</p>
							{/if}
						</div>
					{/if}
				</div>
			{/if}
		{/snippet}
	</StudioToolbar>

	<!-- Validation, Conflict & Runtime Error Bar -->
	{#if activeStore.lastError || (activeStore.conflict && !readonly)}
		<div
			role="alert"
			class="flex items-center justify-between gap-2 border-b border-failed bg-failed-surface px-3 py-1.5 text-micro text-failed-text"
		>
			<span>
				{activeStore.lastError ??
					'Someone else saved a newer version of this workflow. Load that version (Undo brings yours back) or overwrite it with yours.'}
			</span>
			{#if activeStore.conflict && !readonly}
				<div class="flex shrink-0 items-center gap-3" data-testid="studio-save-conflict">
					<button
						type="button"
						class="text-2xs font-medium underline"
						onclick={() => void activeStore.takeTheirs()}
					>
						Load that version
					</button>
					<button
						type="button"
						class="text-2xs font-medium underline"
						onclick={() => void handleOverwrite()}
					>
						Overwrite with yours
					</button>
				</div>
			{:else}
				<button
					type="button"
					class="text-2xs font-medium underline"
					onclick={() => (activeStore.lastError = null)}
				>
					Dismiss
				</button>
			{/if}
		</div>
	{/if}

	<!-- Main Workspace Area: Canvas / Split / Code + Docked Inspector -->
	<div class="flex min-h-0 flex-1 flex-col overflow-hidden lg:flex-row">
		<div bind:this={splitContainerEl} class="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
			{#if activeStore.viewMode === 'flow'}
				<div class="min-h-0 min-w-0 flex-1 overflow-hidden">
					<StudioCanvas
						flowGraph={activeFlowGraph}
						selectedNodeId={activeStore.selectedNodeId}
						hoveredNodeId={activeStore.hoveredNodeId}
						showBindings={activeStore.showBindings}
						showNotes={activeStore.showNotes}
						showSnapshotWeights={activeStore.showSnapshotWeights}
						diagnostics={activeStore.allDiagnostics}
						{horizonByStep}
						hasSyntaxError={activeStore.hasSyntaxError}
						readonly={editLocked}
						initialViewport={activeStore.layoutSidecar.viewport}
						runSteps={effectiveRunSteps}
						runMode={inRunMode}
						{runFinished}
						onSelectNode={handleSelectNode}
						onHoverNode={(id: string | null) => (activeStore.hoveredNodeId = id)}
						onNodeContextMenu={handleNodeContextMenu}
						onInsertAt={handleOpenStepPicker}
						onToggleCollapse={(id: string) => void activeStore.toggleContainerCollapsed(id)}
						onInspectBinding={(b: CollapsedBindingSummary) => handleSelectNode(b.nodeId)}
						onViewportChange={(vp: Viewport) => activeStore.setViewport(vp)}
					/>
				</div>
			{:else if activeStore.viewMode === 'code'}
				<div class="min-h-0 min-w-0 flex-1 overflow-hidden">
					<LispCodePane
						bind:this={codePaneRef}
						source={activeStore.lispSource}
						diagnostics={activeStore.allDiagnostics}
						flowGraph={activeFlowGraph}
						scope={activeStore.selectedScope}
						selectedNodeId={activeStore.selectedNodeId}
						showBindings={activeStore.showBindings}
						readonly={editLocked}
						hasSyntaxError={activeStore.hasSyntaxError}
						onChange={(next: string) => void activeStore.setSource(next)}
						onCursorNodeSelect={handleCursorNodeSelect}
						onFormat={() => void activeStore.format()}
						onApplyQuickFix={(d: DiagnosticView) => void applyDiagnosticFix(d)}
					/>
				</div>
			{:else}
				<!-- Split opens fitted to its narrower pane: a viewport saved in Flow would cut it off. -->
				<div class="studio-split-panes" style:--split-ratio={splitPercent}>
					<div class="min-h-48 min-w-0 flex-1 overflow-hidden lg:min-h-0">
						<StudioCanvas
							flowGraph={activeFlowGraph}
							selectedNodeId={activeStore.selectedNodeId}
							hoveredNodeId={activeStore.hoveredNodeId}
							showBindings={activeStore.showBindings}
							showNotes={activeStore.showNotes}
							showSnapshotWeights={activeStore.showSnapshotWeights}
							diagnostics={activeStore.allDiagnostics}
							{horizonByStep}
							hasSyntaxError={activeStore.hasSyntaxError}
							readonly={editLocked}
							initialViewport={undefined}
							runSteps={effectiveRunSteps}
							runMode={inRunMode}
							{runFinished}
							onSelectNode={handleSelectNode}
							onHoverNode={(id: string | null) => (activeStore.hoveredNodeId = id)}
							onNodeContextMenu={handleNodeContextMenu}
							onInsertAt={handleOpenStepPicker}
							onToggleCollapse={(id: string) => void activeStore.toggleContainerCollapsed(id)}
							onInspectBinding={(b: CollapsedBindingSummary) => handleSelectNode(b.nodeId)}
							onViewportChange={(vp: Viewport) => activeStore.setViewport(vp)}
						/>
					</div>

					<button
						type="button"
						aria-label="Resize canvas and code panes"
						class="studio-split-handle"
						onpointerdown={handleSplitterPointerDown}
						onkeydown={(e) => {
							if (e.key === 'ArrowLeft') {
								e.preventDefault();
								splitPercent = Math.max(25, splitPercent - 3);
							} else if (e.key === 'ArrowRight') {
								e.preventDefault();
								splitPercent = Math.min(75, splitPercent + 3);
							}
						}}
					></button>

					<div
						class="min-h-48 min-w-0 flex-1 overflow-hidden border-t border-hairline lg:min-h-0 lg:border-t-0 lg:border-l"
					>
						<LispCodePane
							bind:this={codePaneRef}
							source={activeStore.lispSource}
							diagnostics={activeStore.allDiagnostics}
							flowGraph={activeFlowGraph}
							scope={activeStore.selectedScope}
							selectedNodeId={activeStore.selectedNodeId}
							showBindings={activeStore.showBindings}
							readonly={editLocked}
							hasSyntaxError={activeStore.hasSyntaxError}
							onChange={(next: string) => void activeStore.setSource(next)}
							onCursorNodeSelect={handleCursorNodeSelect}
							onFormat={() => void activeStore.format()}
							onApplyQuickFix={(d: DiagnosticView) => void applyDiagnosticFix(d)}
						/>
					</div>
				</div>
			{/if}

			{#if bottomDrawer}
				<div class="shrink-0 border-t border-hairline bg-white">
					{@render bottomDrawer()}
				</div>
			{:else if canRun}
				<div class="shrink-0 border-t border-hairline bg-white">
					<div class="flex items-center justify-between px-3 py-1.5">
						<div class="flex items-center gap-1.5">
							<button
								type="button"
								aria-expanded={replSession.open}
								onclick={() => (replSession.open = !replSession.open)}
								class="rounded-control border border-hairline px-2.5 py-1 text-micro font-medium transition-colors {replSession.open
									? 'bg-selected text-ink'
									: 'bg-tint text-secondary hover:text-ink'}"
							>
								REPL
							</button>
							<button
								type="button"
								disabled={activeStore.hasErrorDiagnostics || activeStore.hasSyntaxError}
								onclick={() => (dryRunOpen = true)}
								data-testid="dry-run"
								class="rounded-control border border-hairline bg-tint px-2.5 py-1 text-micro font-medium text-secondary transition-colors hover:text-ink disabled:opacity-50"
							>
								Dry run
							</button>
							<button
								type="button"
								aria-expanded={horizonOpen}
								data-testid="studio-horizon-toggle"
								onclick={() => {
									horizonOpen = !horizonOpen;
									if (horizonOpen) {
										replSession.open = false;
										void activeStore.refreshHorizonPlan();
									}
								}}
								class="inline-flex items-center gap-1.5 rounded-control border border-hairline px-2.5 py-1 text-micro font-medium transition-colors {horizonOpen
									? 'bg-selected text-ink'
									: 'bg-tint text-secondary hover:text-ink'}"
							>
								<span>Snapshots</span>
								{#if activeStore.horizonDiagnostics.length > 0}
									<span
										class="rounded-full bg-waiting-surface px-1.5 text-2xs font-semibold text-waiting-strong"
									>
										{activeStore.horizonDiagnostics.length}
									</span>
								{/if}
							</button>
						</div>
						{#if !editLocked && activeStore.workflowId && can('workflow:update')}
							<button
								type="button"
								disabled={activeStore.compiling ||
									activeStore.saving ||
									activeStore.publishing ||
									activeStore.hasErrorDiagnostics ||
									activeStore.hasSyntaxError ||
									activeStore.conflict !== null}
								onclick={() => void handleForceRebuild()}
								data-testid="studio-force-rebuild"
								class="rounded-control border border-hairline bg-tint px-2.5 py-1 text-micro font-medium text-secondary transition-colors hover:text-ink disabled:opacity-50"
							>
								{activeStore.compiling ? 'Rebuilding…' : 'Force rebuild'}
							</button>
						{/if}
					</div>
					{#if replSession.open}
						<ReplDrawer
							session={replSession}
							flowGraph={activeFlowGraph}
							onClose={() => (replSession.open = false)}
						/>
					{:else if horizonOpen}
						<HorizonDrawer
							plan={activeStore.horizonPlan}
							diagnostics={activeStore.horizonDiagnostics}
							loading={activeStore.horizonLoading}
							error={activeStore.horizonError}
							onJumpToDiagnostic={(d: DiagnosticView) => void jumpToDiagnostic(d)}
							onSelectStep={(stepId: string) => handleSelectNode(stepId)}
							onClose={() => (horizonOpen = false)}
						/>
					{/if}
				</div>
			{/if}
		</div>

		<div class="studio-inspector-dock min-h-0 overflow-hidden">
			<StudioInspector
				flowGraph={activeFlowGraph}
				lispSource={activeStore.lispSource}
				selectedNode={activeStore.selectedNode}
				diagnostics={activeStore.allDiagnostics}
				scope={activeStore.selectedScope}
				horizonSummary={selectedHorizonSummary}
				readonly={editLocked}
				runSteps={effectiveRunSteps}
				runId={inRunMode ? activeOverlayRunId : null}
				runDetail={runOverlay.runDetail}
				runReach={currentRunReach}
				onApplyEdit={(edit: UiEdit) => activeStore.applyEdit(edit)}
				onApplyQuickFix={(d: DiagnosticView) => void applyDiagnosticFix(d)}
				onSelectNode={(id: string) => handleSelectNode(id)}
				onOpenHelpers={() => (helpersOpen = true)}
				onTestStepInRepl={effectiveTestStepInRepl}
				onReplayFromStepInRepl={effectiveReplayFromStepInRepl}
				onRequestConfirmWarning={handleRequestConfirmWarning}
			/>
		</div>
	</div>

	<HelpersDrawer
		bind:open={helpersOpen}
		flowGraph={activeFlowGraph}
		readonly={editLocked}
		onApplyEdit={(edit: UiEdit) => activeStore.applyEdit(edit)}
		onSelectNode={(id: string) => handleSelectNode(id)}
	/>

	<StepPickerDialog
		bind:open={stepPickerOpen}
		anchor={stepPickerAnchor}
		at={stepPickerAt}
		flowGraph={activeFlowGraph}
		readonly={editLocked}
		onApplyEdit={(edit: UiEdit) => activeStore.applyEdit(edit)}
	/>

	{#if duplicateOpen && activeStore.workflowId}
		<DuplicateWorkflowDialog
			workflowId={activeStore.workflowId}
			name={activeStore.workflowName || 'Workflow'}
			spaceId={activeStore.spaceId}
			onclose={() => (duplicateOpen = false)}
		/>
	{/if}

	<NodeContextMenu
		bind:open={contextMenuOpen}
		x={contextMenuX}
		y={contextMenuY}
		node={contextMenuNode}
		flowGraph={activeFlowGraph}
		readonly={editLocked}
		onApplyEdit={(edit: UiEdit) => activeStore.applyEdit(edit)}
		onRequestConfirmWarning={handleRequestConfirmWarning}
	/>

	<!-- Downstream Consumer / Dependency Warning AlertDialog -->
	<dialog
		bind:this={warningDialogEl}
		role="alertdialog"
		aria-label={warningTitle || 'Downstream consumers warning'}
		aria-describedby="studio-warning-message"
		onclick={(e) => {
			if (e.target === warningDialogEl) warningDialogEl?.close();
		}}
		onclose={() => {
			warningOpen = false;
			warningEdit = null;
		}}
		class="m-auto w-dialog rounded-panel border border-hairline bg-white p-6 shadow-dialog backdrop:bg-ink/25"
		style:--dialog-width="440px"
	>
		{#if warningOpen}
			<h2 class="text-title font-semibold text-ink">{warningTitle}</h2>
			<p id="studio-warning-message" class="mt-2 text-support text-secondary">{warningMessage}</p>
			<div class="mt-5 flex items-center justify-end gap-2">
				<Button
					type="button"
					variant="text"
					onclick={() => {
						warningOpen = false;
						warningEdit = null;
					}}
				>
					Cancel
				</Button>
				<Button type="button" variant="danger" onclick={() => void handleConfirmWarning()}>
					Confirm
				</Button>
			</div>
		{/if}
	</dialog>

	<!-- Test run: the workflow's inputs, each with the control its type needs -->
	<Dialog bind:open={runDialogOpen} title="Test run" width={460}>
		<form
			class="mt-4 flex flex-col gap-4"
			onsubmit={handleRunDialogSubmit}
			novalidate
			data-testid="studio-run-dialog"
		>
			<div data-testid="run-label-field">
				<label
					for="run-label"
					class="mb-1 block text-support font-medium text-ink"
					title="The record's key"
				>
					Label{#if !runLabelAsk.required}<span class="font-normal text-muted">
							· optional
						</span>{/if}
				</label>
				<input
					id="run-label"
					type="text"
					autocomplete="off"
					spellcheck="false"
					placeholder="order-4711"
					required={runLabelAsk.required}
					aria-invalid={runLabelError ? 'true' : undefined}
					aria-describedby="run-label-hint"
					bind:value={runLabelDraft}
					oninput={() => (runLabelError = null)}
					class="h-8 w-full rounded-control border bg-white px-2.5 mono text-support text-ink {runLabelError
						? 'border-failed'
						: 'border-line'}"
				/>
				<p
					id="run-label-hint"
					class="mt-1 text-meta {runLabelError ? 'text-failed-text' : 'text-muted'}"
					role={runLabelError ? 'alert' : undefined}
				>
					{runLabelError ?? runLabelAsk.hint}
				</p>
			</div>
			<RunInputsForm
				schema={runInputSchema}
				bind:drafts={runDrafts}
				errors={runInputErrors}
				connections={runConnections}
				disabled={activeStore.running}
				bind:moreOpen={runMoreOpen}
				onedit={onRunInputEdit}
			/>
			<div class="border-t border-row pt-3">
				<RunPermissionsEditor bind:value={runPermissions} disabled={activeStore.running} />
			</div>
			{#if runError}
				<p class="text-support text-failed-text" role="alert" data-testid="run-error">{runError}</p>
			{/if}
			<div class="flex items-center justify-end gap-2 pt-2">
				<Button type="button" variant="secondary" onclick={() => (runDialogOpen = false)}>
					Cancel
				</Button>
				<Button type="submit" variant="primary" disabled={activeStore.running}>
					{activeStore.running ? 'Starting…' : 'Run'}
				</Button>
			</div>
		</form>
	</Dialog>

	<DryRunDialog
		bind:open={dryRunOpen}
		workflowId={activeStore.workflowId}
		version={activeStore.version}
		source={activeStore.lispSource}
		initialData={activeFlowGraph ? seedWorkflowSampleData(activeFlowGraph.config) : {}}
	/>

	<PublishDialog
		bind:open={publishOpen}
		version={publishVersion}
		liveVersion={activeStore.publishedVersion}
		changes={activeStore.draftChanges}
		upgradeReport={activeStore.upgradeReport}
		upgradeDiffLoading={activeStore.upgradeDiffLoading}
		{errorCount}
		error={activeStore.lastError}
		publishing={activeStore.publishing}
		{parkedRunsCount}
		onUpgradeParkedRuns={canRun && publishVersion > 1 ? handleUpgradeParkedFromPublish : undefined}
		onconfirm={() => void handlePublish()}
	/>

	<UpgradeParkedRunsDialog
		bind:open={upgradeParkedOpen}
		workflowId={activeStore.workflowId}
		workflowName={activeStore.workflowName}
		liveVersion={upgradeTargetVersion ?? activeStore.publishedVersion ?? activeStore.version}
		upgradeReport={activeStore.upgradeReport}
	/>

	<Dialog
		open={leaveTo !== null}
		title="Leave without your changes?"
		width={420}
		onclose={() => (leaveTo = null)}
	>
		<p class="mt-2 text-support text-secondary" data-testid="unsaved-leave">
			Your last changes have a problem, so they are not saved yet. Leave now and they are lost.
		</p>
		<div class="mt-5 flex items-center justify-end gap-2">
			<Button type="button" variant="secondary" onclick={() => (leaveTo = null)}>
				Keep editing
			</Button>
			<Button type="button" variant="danger" onclick={leaveAnyway} testid="leave-unsaved">
				Leave
			</Button>
		</div>
	</Dialog>
	<Dialog
		bind:open={discardOpen}
		title="Discard the draft?"
		width={420}
		onclose={() => (discardError = null)}
	>
		<p class="mt-2 text-support text-secondary">
			The editor goes back to version {liveVersion}, the live one. Your changes since then are
			removed, and Undo cannot bring them back.
		</p>
		{#if discardError}
			<p role="alert" class="mt-3 text-support text-failed-text" data-testid="studio-discard-error">
				{discardError}
			</p>
		{/if}
		<div class="mt-5 flex items-center justify-end gap-2">
			<Button
				type="button"
				variant="secondary"
				disabled={activeStore.discarding}
				onclick={() => {
					discardError = null;
					discardOpen = false;
				}}
			>
				Keep editing
			</Button>
			<Button
				type="button"
				variant="danger"
				disabled={activeStore.discarding}
				aria-busy={activeStore.discarding}
				onclick={() => void handleDiscard()}
			>
				{activeStore.discarding ? 'Discarding…' : 'Discard draft'}
			</Button>
		</div>
	</Dialog>
</div>
