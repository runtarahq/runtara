<script lang="ts">
	import { setContext } from 'svelte';
	import {
		Background,
		BackgroundVariant,
		SvelteFlow,
		type EdgeTypes,
		type NodeTypes
	} from '@xyflow/svelte';
	import type { RunStep } from '#lib/api/types.js';
	import {
		layoutFlowGraph,
		ownerNodeId,
		type StudioFlowEdge,
		type StudioFlowNode
	} from '../layout';
	import { runReach } from '../run-words';
	import type { NodeHorizonSummary } from '../horizon/horizon-words';
	import type {
		CollapsedBindingSummary,
		DiagnosticView,
		FlowGraphView,
		InsertAnchor,
		Viewport
	} from '../types';
	import CanvasViewport from './CanvasViewport.svelte';
	import { STUDIO_CANVAS_ACTIONS_KEY, centreOf, type StudioCanvasActionsContext } from './context';
	import { fitViewport, graphExtent } from './viewport';
	import ControlPlusEdge from './edges/ControlPlusEdge.svelte';
	import DataFlowEdge from './edges/DataFlowEdge.svelte';
	import BindingChipNode from './nodes/BindingChipNode.svelte';
	import BranchHeaderNode from './nodes/BranchHeaderNode.svelte';
	import ContainerBoxNode from './nodes/ContainerBoxNode.svelte';
	import NoteCard from './nodes/NoteCard.svelte';
	import MergeNode from './nodes/MergeNode.svelte';
	import StartFinishNode from './nodes/StartFinishNode.svelte';
	import StepCardNode from './nodes/StepCardNode.svelte';
	import './studio-canvas.css';

	let {
		flowGraph = null,
		selectedNodeId = undefined,
		hoveredNodeId = undefined,
		showBindings = true,
		showNotes = true,
		showSnapshotWeights = false,
		diagnostics = [],
		horizonByStep = null,
		hasSyntaxError = false,
		readonly = false,
		height = '100%',
		label = 'Workflow studio canvas',
		initialViewport = undefined,
		runSteps = null,
		runMode = undefined,
		runFinished = false,
		onSelectNode,
		onHoverNode,
		onNodeContextMenu,
		onInsertAt,
		onToggleCollapse,
		onInspectBinding,
		onViewportChange
	}: {
		flowGraph?: FlowGraphView | null;
		selectedNodeId?: string | null;
		hoveredNodeId?: string | null;
		showBindings?: boolean;
		/** Note cards beside their nodes; off leaves a glyph on each node with a note. */
		showNotes?: boolean;
		/** Optional snapshot-weight and wave-overlap pill overlay on cards/containers. */
		showSnapshotWeights?: boolean;
		/** Diagnostics to show as compact error/warning dots on canvas cards. */
		diagnostics?: DiagnosticView[];
		/** Indexed HorizonPlan summaries by step id. */
		horizonByStep?: Map<string, NodeHorizonSummary> | null;
		hasSyntaxError?: boolean;
		readonly?: boolean;
		height?: number | string;
		label?: string;
		initialViewport?: Viewport;
		runSteps?: Record<string, RunStep> | Map<string, RunStep> | null;
		/** A run on the canvas: the way it took in ink, the rest faded. Defaults to "has runSteps". */
		runMode?: boolean;
		/** The run finished: its Done is reached. */
		runFinished?: boolean;
		onSelectNode?: (nodeId: string | null) => void;
		onHoverNode?: (nodeId: string | null) => void;
		onNodeContextMenu?: (nodeId: string, event: MouseEvent) => void;
		/** `at`: the clicked "+"'s centre in viewport coordinates, to open the step picker beside it. */
		onInsertAt?: (anchor: InsertAnchor, at?: { x: number; y: number }) => void;
		onToggleCollapse?: (nodeId: string) => void;
		onInspectBinding?: (binding: CollapsedBindingSummary) => void;
		onViewportChange?: (viewport: Viewport) => void;
	} = $props();

	const nodeTypes: NodeTypes = {
		startFinish: StartFinishNode,
		stepCard: StepCardNode,
		bindingChip: BindingChipNode,
		branchHeader: BranchHeaderNode,
		merge: MergeNode,
		containerBox: ContainerBoxNode,
		noteCard: NoteCard
	};

	const edgeTypes: EdgeTypes = {
		controlPlus: ControlPlusEdge,
		dataflow: DataFlowEdge
	};

	let internalSelectedId = $state<string | null>(null);
	let internalHoveredId = $state<string | null>(null);

	const effectiveSelectedId = $derived(
		selectedNodeId !== undefined ? selectedNodeId : internalSelectedId
	);
	const effectiveHoveredId = $derived(
		hoveredNodeId !== undefined ? hoveredNodeId : internalHoveredId
	);
	const focusNodeId = $derived(effectiveHoveredId ?? effectiveSelectedId ?? null);

	/** Start → Done and nothing else: where the first step goes. */
	const firstStepAnchor = $derived.by<InsertAnchor | null>(() => {
		if (!flowGraph) return null;
		const onlyEnds = flowGraph.nodes.every(
			(n) => n.kind === 'Start' || n.kind === 'Finish' || n.kind === 'Merge'
		);
		if (!onlyEnds) return null;
		return flowGraph.edges.find((e) => e.from === 'start' && e.insertAnchor)?.insertAnchor ?? null;
	});

	const baseLayout = $derived.by(() => {
		if (!flowGraph) {
			return { nodes: [] as StudioFlowNode[], edges: [] as StudioFlowEdge[] };
		}
		return layoutFlowGraph(flowGraph, { showNotes });
	});

	const focusDfEdges = $derived.by(() => {
		if (!focusNodeId) return [] as StudioFlowEdge[];
		return baseLayout.edges.filter(
			(e) =>
				e.data?.kind === 'dataflow' &&
				(e.data.dataFlow.fromNodeId === focusNodeId || e.data.dataFlow.toNodeId === focusNodeId)
		);
	});

	const hasActiveFocus = $derived(focusNodeId !== null && focusDfEdges.length > 0);

	const participatingNodeIds = $derived.by(() => {
		const set: Record<string, true> = {};
		if (!hasActiveFocus || !focusNodeId) return set;
		set[focusNodeId] = true;
		for (const edge of focusDfEdges) {
			if (edge.data?.kind === 'dataflow') {
				set[edge.data.dataFlow.fromNodeId] = true;
				set[edge.data.dataFlow.toNodeId] = true;
			}
		}
		return set;
	});

	const syncedNodes = $derived<StudioFlowNode[]>(
		baseLayout.nodes.map((n) => {
			const isSelected = Boolean(effectiveSelectedId && n.id === effectiveSelectedId);
			if (n.selected === isSelected && n.draggable === false) {
				return n;
			}
			return {
				...n,
				selected: isSelected,
				draggable: false
			};
		})
	);

	// Control edges always; data flow only for the focused step's producers and consumers.
	const visibleEdges = $derived.by<StudioFlowEdge[]>(() => {
		const out: StudioFlowEdge[] = [];
		for (const edge of baseLayout.edges) {
			if (edge.data?.kind === 'control') {
				out.push(edge);
				continue;
			}
			if (edge.data?.kind !== 'dataflow' || focusNodeId === null) continue;
			const df = edge.data.dataFlow;
			if (df.fromNodeId !== focusNodeId && df.toNodeId !== focusNodeId) continue;
			out.push({
				...edge,
				data: {
					...edge.data,
					direction: df.fromNodeId === focusNodeId ? 'downstream' : 'upstream',
					dimmed: false
				}
			});
		}
		return out;
	});

	let flowNodes = $state.raw<StudioFlowNode[]>([]);
	let flowEdges = $state.raw<StudioFlowEdge[]>([]);

	$effect.pre(() => {
		flowNodes = syncedNodes;
	});
	$effect.pre(() => {
		flowEdges = visibleEdges;
	});

	function lookupRunStep(
		runtimeStepId?: string,
		altRuntimeStepIds?: string[]
	): RunStep | undefined {
		if (!runSteps) return undefined;
		const read = (id: string): RunStep | undefined =>
			runSteps instanceof Map ? runSteps.get(id) : runSteps[id];
		if (runtimeStepId) {
			const primary = read(runtimeStepId);
			if (primary) return primary;
		}
		if (altRuntimeStepIds) {
			for (const altId of altRuntimeStepIds) {
				const alt = read(altId);
				if (alt) return alt;
			}
		}
		return undefined;
	}

	const inRunMode = $derived(runMode ?? runSteps !== null);
	const reach = $derived(
		inRunMode && flowGraph && runSteps
			? runReach(flowGraph, (n) => lookupRunStep(n.runtimeStepId, n.altRuntimeStepIds), runFinished)
			: null
	);

	const diagnosticsByNode = $derived.by(() => {
		const map: Record<string, DiagnosticView[]> = {};
		for (const d of diagnostics) {
			if (!d.nodeId) continue;
			(map[d.nodeId] ??= []).push(d);
		}
		return map;
	});

	const actionsCtx: StudioCanvasActionsContext = {
		getReadonly: () => readonly,
		getSelectedNodeId: () => effectiveSelectedId,
		getHoveredNodeId: () => effectiveHoveredId,
		isNodeDimmed: (nodeId) => hasActiveFocus && !participatingNodeIds[nodeId],
		isNodeHighlighted: (nodeId) =>
			hasActiveFocus && nodeId !== focusNodeId && Boolean(participatingNodeIds[nodeId]),
		hasActiveDataFlowFocus: () => hasActiveFocus,
		getRunStep: lookupRunStep,
		getRunReach: (nodeId) => (reach ? (reach.nodes[nodeId] ?? false) : null),
		getEdgeRunTaken: (edgeId) => (reach ? (reach.edges[edgeId] ?? false) : null),
		getNodeDiagnostics: (nodeId) => diagnosticsByNode[nodeId] ?? [],
		getNodeHorizon: (nodeId) =>
			showSnapshotWeights && horizonByStep ? (horizonByStep.get(nodeId) ?? null) : null,
		onSelectNode: (nodeId) => {
			internalSelectedId = nodeId;
			onSelectNode?.(nodeId);
		},
		onNodeContextMenu: (nodeId, event) => {
			onNodeContextMenu?.(nodeId, event);
		},
		onInsertAt: (anchor, at) => {
			if (!readonly) onInsertAt?.(anchor, at);
		},
		onToggleCollapse: (nodeId) => {
			onToggleCollapse?.(nodeId);
		},
		onInspectBinding: (binding) => {
			onInspectBinding?.(binding);
		}
	};
	setContext(STUDIO_CANVAS_ACTIONS_KEY, actionsCtx);

	const heightStyle = $derived(typeof height === 'number' ? `${height}px` : height);
	const savedViewport = $derived(initialViewport ?? flowGraph?.viewport);

	// First open: fitted, never below a readable zoom, Starts at the top, centred on the main line.
	let paneWidth = $state(0);
	let paneHeight = $state(0);
	const extent = $derived(graphExtent(baseLayout.nodes));
	const fittedViewport = $derived.by<Viewport | null>(() => {
		if (!extent.bounds || paneWidth <= 0 || paneHeight <= 0) return null;
		return fitViewport(extent.bounds, paneWidth, paneHeight, extent.spineX);
	});
	// Read once, when Svelte Flow mounts; CanvasViewport fits later if the graph arrives after.
	const mountViewport = $derived(savedViewport ?? fittedViewport ?? undefined);

	/** The fit is not a move the author made: it is not saved as their viewport. */
	function isFitted(vp: Viewport): boolean {
		const f = fittedViewport;
		return (
			f !== null &&
			Math.abs(f.x - vp.x) < 0.5 &&
			Math.abs(f.y - vp.y) < 0.5 &&
			Math.abs(f.zoom - vp.zoom) < 0.001
		);
	}
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
	class="studio-flow relative h-canvas overflow-hidden"
	style:--canvas-height={heightStyle}
	role="group"
	aria-label={label}
	data-testid="studio-canvas"
	data-show-bindings={showBindings ? 'true' : 'false'}
	data-run-mode={reach ? 'true' : undefined}
	bind:clientWidth={paneWidth}
	bind:clientHeight={paneHeight}
	onkeydown={(e) => {
		if (e.key === 'Escape') {
			internalSelectedId = null;
			onSelectNode?.(null);
		}
	}}
>
	{#if firstStepAnchor && !hasSyntaxError}
		<!-- A new workflow: Start and Done only. Invite the first step, just under them (audit P0). -->
		<div
			class="pointer-events-none absolute inset-x-0 top-56 z-30 flex justify-center"
			data-testid="studio-first-step"
		>
			<div
				class="pointer-events-auto flex flex-col items-center gap-2 rounded-container border border-hairline bg-white px-6 py-5 text-center shadow-xs"
			>
				<p class="text-support font-medium text-ink">This workflow has no steps yet.</p>
				<p class="text-meta text-muted">Add what it should do first; it runs after Start.</p>
				{#if !readonly}
					<button
						type="button"
						class="mt-1 rounded-control border border-line bg-white px-3 py-1.5 text-support font-medium text-ink hover:bg-row"
						onclick={(e) => onInsertAt?.(firstStepAnchor, centreOf(e.currentTarget))}
					>
						+ Add the first step
					</button>
				{/if}
			</div>
		</div>
	{/if}

	{#if hasSyntaxError}
		<div
			data-testid="studio-syntax-paused-banner"
			role="status"
			class="pointer-events-none absolute top-3 left-1/2 z-40 -translate-x-1/2 rounded-full border border-waiting-border bg-waiting-surface px-3 py-1 text-micro font-medium text-waiting-strong shadow-xs"
		>
			Syntax error — canvas paused
		</div>
	{/if}

	<SvelteFlow
		bind:nodes={flowNodes}
		bind:edges={flowEdges}
		{nodeTypes}
		{edgeTypes}
		aria-label={label}
		initialViewport={mountViewport}
		minZoom={0.2}
		maxZoom={2}
		nodesDraggable={false}
		nodesConnectable={false}
		elementsSelectable={true}
		selectNodesOnDrag={false}
		selectionOnDrag={false}
		panOnDrag={true}
		zoomOnDoubleClick={false}
		deleteKey={null}
		onbeforedelete={() => Promise.resolve(false)}
		proOptions={{ hideAttribution: true }}
		onnodeclick={({ node }) => {
			const id = ownerNodeId(node.id);
			internalSelectedId = id;
			onSelectNode?.(id);
		}}
		onnodepointerenter={({ node }) => {
			const id = ownerNodeId(node.id);
			internalHoveredId = id;
			onHoverNode?.(id);
		}}
		onnodepointerleave={({ node }) => {
			if (internalHoveredId === ownerNodeId(node.id)) {
				internalHoveredId = null;
			}
			onHoverNode?.(null);
		}}
		onnodecontextmenu={({ node, event }) => {
			event.preventDefault();
			// The menu is about this step: select it, so it (not the hovered one's data flow) is lit.
			const id = ownerNodeId(node.id);
			internalSelectedId = id;
			internalHoveredId = id;
			onSelectNode?.(id);
			onNodeContextMenu?.(id, event);
		}}
		onpaneclick={() => {
			internalSelectedId = null;
			onSelectNode?.(null);
		}}
		onmoveend={(_event, viewport) => {
			if (!isFitted(viewport)) onViewportChange?.(viewport);
		}}
	>
		<Background variant={BackgroundVariant.Dots} gap={16} size={1.2} />
		<CanvasViewport fit={fittedViewport} autoFit={!savedViewport} />
	</SvelteFlow>
</div>
