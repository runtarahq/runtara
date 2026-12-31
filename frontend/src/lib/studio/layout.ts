import type { Edge, Node } from '@xyflow/svelte';
import type {
	CollapsedBindingSummary,
	DataFlowEdge as RustDataFlowEdge,
	FlowEdge,
	FlowEdgeKind,
	FlowGraphView,
	FlowNode,
	InsertAnchor,
	SlotReturnView
} from './types';
import {
	branchPillWords,
	catchWords,
	workflowInputNames,
	workflowOutputNames
} from './canvas/card-words';
import { branchWords, sentenceCase } from './words';

export type StudioNodeType =
	| 'startFinish'
	| 'stepCard'
	| 'bindingChip'
	| 'branchHeader'
	| 'merge'
	| 'containerBox'
	| 'noteCard';

export type StudioEdgeType = 'controlPlus' | 'dataflow';

export type SlotHandleLayout = {
	slot: string;
	label: string;
	x: number;
	topY: number;
	bottomY: number;
	width: number;
	height: number;
	kind: 'body' | 'branch' | 'catch' | 'onWait';
	isEmpty: boolean;
	hasSelfEdge?: boolean;
	slotReturn?: SlotReturnView;
	frameX?: number;
	frameY?: number;
	frameWidth?: number;
	frameHeight?: number;
};

export type StudioNodeData = {
	flowNode?: FlowNode;
	/** noteCard: the note's text and the node it annotates. */
	noteText?: string;
	noteForId?: string;
	/** The node has a note, but notes are hidden: show a glyph instead of the card. */
	noteHidden?: boolean;
	collapsedStepCount?: number;
	slotHandles?: SlotHandleLayout[];
	onWaitSignalVar?: string;
	/** Start: the workflow's input names ("Starts with sku, qty"). */
	startInputs?: string[];
	/** Finish: the workflow's declared outputs, used when the return is not a map literal. */
	workflowOutputs?: string[];
};

export type StudioEdgeData =
	| {
			kind: 'control';
			flowEdge: FlowEdge;
			edgeKind: FlowEdgeKind;
			label?: string;
			collapsedBindings: CollapsedBindingSummary[];
			insertAnchor?: InsertAnchor;
			routeViaX?: number;
			isSelfEdge?: boolean;
	  }
	| {
			kind: 'dataflow';
			dataFlow: RustDataFlowEdge;
			laneIndex: number;
			direction: 'upstream' | 'downstream';
			dimmed: boolean;
	  };

export type StudioFlowNode = Node<StudioNodeData, StudioNodeType>;
export type StudioFlowEdge = Edge<StudioEdgeData, StudioEdgeType>;

export type LayoutOptions = {
	verticalGap?: number;
	bindingGap?: number;
	branchGutter?: number;
	branchTopGap?: number;
	mergeTopGap?: number;
	containerPadX?: number;
	containerHeaderHeight?: number;
	containerPadTop?: number;
	containerPadBottom?: number;
	parallelJoinBarHeight?: number;
	slotHeaderHeight?: number;
	emptySlotWidth?: number;
	emptySlotHeight?: number;
	/** Show each node's note as a card in a gutter beside it (default true). */
	showNotes?: boolean;
};

export type LayoutResult = {
	nodes: StudioFlowNode[];
	edges: StudioFlowEdge[];
};

export type AbsRect = {
	x: number;
	y: number;
	width: number;
	height: number;
};

export const DEFAULT_LAYOUT_OPTIONS: Required<LayoutOptions> = {
	verticalGap: 44,
	bindingGap: 32,
	branchGutter: 48,
	branchTopGap: 60,
	mergeTopGap: 52,
	containerPadX: 24,
	containerHeaderHeight: 44,
	containerPadTop: 16,
	containerPadBottom: 24,
	parallelJoinBarHeight: 36,
	slotHeaderHeight: 28,
	emptySlotWidth: 156,
	emptySlotHeight: 76,
	showNotes: true
};

/** A note card sits NOTE_GAP to the right of its node, at most NOTE_WIDTH wide. */
export const NOTE_GAP = 24;
export const NOTE_WIDTH = 240;
const NOTE_LINE_HEIGHT = 16;
const NOTE_PAD_Y = 16;
const NOTE_CHARS_PER_LINE = 34;

/**
 * One width for everything on a line (spec 15, "A step is a card of fixed width"): Starts, ends,
 * value chips, Yes / no headers and step cards share it, so the main line never wobbles.
 */
export const CARD_WIDTH = 280;
const START_FINISH_SIZE = { width: CARD_WIDTH, height: 42 };
const BINDING_CHIP_SIZE = { width: CARD_WIDTH, height: 36 };
const STEP_CARD_SIZE = { width: CARD_WIDTH, height: 76 };
const BRANCH_HEADER_SIZE = { width: CARD_WIDTH, height: 54 };
const MERGE_SIZE = { width: 14, height: 14 };
const COLLAPSED_CONTAINER_SIZE = { width: 280, height: 72 };
const WAIT_CARD_WIDTH = 220;
const WAIT_CARD_HEIGHT = 76;
const TRY_CATCH_GUTTER = 48;
const TRY_CATCH_COL_GUTTER = 28;

export function isBoxContainer(node: FlowNode): boolean {
	return (
		node.kind === 'Parallel' ||
		node.kind === 'Split' ||
		node.kind === 'Loop' ||
		node.kind === 'Try' ||
		(node.kind === 'WaitForSignal' && Boolean(node.isContainer))
	);
}

function getStudioNodeType(node: FlowNode): StudioNodeType {
	switch (node.kind) {
		case 'Start':
		case 'Finish':
			return 'startFinish';
		case 'Binding':
			return 'bindingChip';
		case 'If':
		case 'Cond':
		case 'Case':
			return 'branchHeader';
		case 'Merge':
			return 'merge';
		case 'Parallel':
		case 'Split':
		case 'Loop':
		case 'Try':
			return 'containerBox';
		case 'WaitForSignal':
			return node.isContainer ? 'containerBox' : 'stepCard';
		default:
			return 'stepCard';
	}
}

function getLeafDimensions(node: FlowNode): { width: number; height: number } {
	switch (node.kind) {
		case 'Start':
		case 'Finish':
			return START_FINISH_SIZE;
		case 'Binding':
			return BINDING_CHIP_SIZE;
		case 'If':
		case 'Cond':
		case 'Case':
			return BRANCH_HEADER_SIZE;
		case 'Merge':
			return MERGE_SIZE;
		default:
			return STEP_CARD_SIZE;
	}
}

type Placement = {
	flowNode: FlowNode;
	relX: number;
	relY: number;
	width: number;
	height: number;
	visualParentId: string | undefined;
	slotHandles?: SlotHandleLayout[];
	collapsedStepCount?: number;
	onWaitSignalVar?: string;
};

type BranchLaneOffset = {
	branchId: string;
	slot: string;
	deltaFromHeaderCenter: number;
};

type LayoutBox = {
	width: number;
	height: number;
	spineX: number;
	placements: Placement[];
	leadingKind?: FlowNode['kind'];
	trailingKind?: FlowNode['kind'];
};

function getBranchArmSlots(node: FlowNode): string[] {
	if (node.kind === 'If') {
		return ['then', 'else'];
	}
	if (node.kind === 'Cond' && node.detail.kind === 'cond') {
		const slots = (node.detail.arms ?? []).map((_, idx) => `arm:${idx}`);
		if (node.detail.hasElse) slots.push('else');
		return slots;
	}
	if (node.kind === 'Case' && node.detail.kind === 'case') {
		const slots = (node.detail.arms ?? []).map((_, idx) => `arm:${idx}`);
		if (node.detail.hasElse) slots.push('else');
		return slots;
	}
	return [];
}

function shiftScopePlacements(
	placements: Placement[],
	scopeVisualParentId: string | undefined,
	dx: number,
	dy: number
): void {
	if (dx === 0 && dy === 0) return;
	for (const p of placements) {
		if (p.visualParentId === scopeVisualParentId) {
			p.relX += dx;
			p.relY += dy;
		}
	}
}

export function getAbsoluteNodeRects(nodes: StudioFlowNode[]): Map<string, AbsRect> {
	const byId = new Map<string, StudioFlowNode>();
	for (const n of nodes) {
		byId.set(n.id, n);
	}
	const cache = new Map<string, AbsRect>();
	const active = new Set<string>();

	const resolve = (id: string): AbsRect | undefined => {
		const existing = cache.get(id);
		if (existing) return existing;
		if (active.has(id)) return undefined;
		const node = byId.get(id);
		if (!node) return undefined;
		active.add(id);
		const width = node.width ?? 0;
		const height = node.height ?? 0;
		let x = node.position.x;
		let y = node.position.y;
		if (node.parentId) {
			const parentRect = resolve(node.parentId);
			if (parentRect) {
				x += parentRect.x;
				y += parentRect.y;
			}
		}
		active.delete(id);
		const rect: AbsRect = { x, y, width, height };
		cache.set(id, rect);
		return rect;
	};

	for (const n of nodes) {
		resolve(n.id);
	}
	return cache;
}

const NOTE_CARD_PREFIX = 'note:';

/** The canvas id of a node's note card. */
export function noteCardId(nodeId: string): string {
	return `${NOTE_CARD_PREFIX}${nodeId}`;
}

/** The node a canvas id belongs to: a note card resolves to the node it annotates. */
export function ownerNodeId(canvasId: string): string {
	return canvasId.startsWith(NOTE_CARD_PREFIX) ? canvasId.slice(NOTE_CARD_PREFIX.length) : canvasId;
}

function noteHeight(text: string): number {
	let lines = 0;
	for (const line of text.split('\n')) {
		lines += Math.max(1, Math.ceil(line.length / NOTE_CHARS_PER_LINE));
	}
	return NOTE_PAD_Y + lines * NOTE_LINE_HEIGHT;
}

export function layoutFlowGraph(view: FlowGraphView, options: LayoutOptions = {}): LayoutResult {
	const opts: Required<LayoutOptions> = { ...DEFAULT_LAYOUT_OPTIONS, ...options };
	const nodeMap = new Map<string, FlowNode>();
	for (const n of view.nodes) {
		nodeMap.set(n.id, n);
	}

	const visibleAncestorMemo = new Map<string, string>();
	const resolveVisibleAncestor = (nodeId: string): string => {
		const cached = visibleAncestorMemo.get(nodeId);
		if (cached !== undefined) return cached;
		const visited = new Set<string>();
		let cur: string | undefined = nodeId;
		let highestCollapsed: string | undefined;
		while (cur && !visited.has(cur)) {
			visited.add(cur);
			const n = nodeMap.get(cur);
			if (!n) break;
			if (isBoxContainer(n) && Boolean(n.collapsed)) {
				highestCollapsed = n.id;
			}
			cur = n.parentId;
		}
		const resolved = highestCollapsed ?? nodeId;
		visibleAncestorMemo.set(nodeId, resolved);
		return resolved;
	};

	/** A node's note; the workflow's own note belongs to Start. */
	const noteOf = (node: FlowNode): string | undefined => {
		const text = node.kind === 'Start' ? (node.note ?? view.note) : node.note;
		return text?.trim() ? text : undefined;
	};
	/** Width reserved right of a node for its note card, so neighbours are pushed out. */
	const noteGutter = (node: FlowNode): number =>
		opts.showNotes && noteOf(node) ? NOTE_GAP + NOTE_WIDTH : 0;
	const withNoteGutter = (node: FlowNode, box: LayoutBox): LayoutBox => {
		const gutter = noteGutter(node);
		if (gutter === 0) return box;
		// The card sits beside the node's own (header) rect; the gutter only widens the box.
		const own = box.placements.find((p) => p.flowNode.id === node.id);
		const nodeRight = own ? own.relX + own.width : box.width;
		return { ...box, width: Math.max(box.width, nodeRight + gutter) };
	};

	const isNodeHiddenByCollapse = (nodeId: string): boolean => {
		return resolveVisibleAncestor(nodeId) !== nodeId;
	};

	const countDescendants = (containerId: string): number => {
		let count = 0;
		for (const candidate of view.nodes) {
			if (candidate.id === containerId || candidate.kind === 'Merge') continue;
			const visited = new Set<string>([candidate.id]);
			let cur = candidate.parentId;
			while (cur && !visited.has(cur)) {
				visited.add(cur);
				if (cur === containerId) {
					count += 1;
					break;
				}
				cur = nodeMap.get(cur)?.parentId;
			}
		}
		return count;
	};

	const selfEdgeSlotsByContainer = new Map<string, Set<string>>();
	for (const edge of view.edges) {
		if (edge.from !== edge.to) continue;
		const containerNode = nodeMap.get(edge.from);
		if (!containerNode || !isBoxContainer(containerNode) || Boolean(containerNode.collapsed)) {
			continue;
		}
		if (edge.insertAnchor?.kind === 'intoSlot' && edge.insertAnchor.slot) {
			let slots = selfEdgeSlotsByContainer.get(edge.from);
			if (!slots) {
				slots = new Set<string>();
				selfEdgeSlotsByContainer.set(edge.from, slots);
			}
			slots.add(edge.insertAnchor.slot);
		}
	}
	const hasControlSelfEdge = (containerId: string, slot: string): boolean => {
		return selfEdgeSlotsByContainer.get(containerId)?.has(slot) ?? false;
	};

	const resolveSlotForJoin = (fromId: string, containerId: string): string | undefined => {
		const visited = new Set<string>();
		let cur = nodeMap.get(fromId);
		while (cur && !visited.has(cur.id)) {
			visited.add(cur.id);
			if (cur.parentId === containerId && cur.slot) {
				return cur.slot;
			}
			cur = cur.parentId ? nodeMap.get(cur.parentId) : undefined;
		}
		return undefined;
	};

	type SlotEdgeClearance = { top: number; bottom: number };
	const slotEntryRequirements = new Map<string, { hasLabel: boolean; hasCollapsed: boolean }>();
	const slotExitRequirements = new Map<string, { hasLabel: boolean; hasCollapsed: boolean }>();

	for (const edge of view.edges) {
		if (edge.from === edge.to) continue;
		const hasLabel = Boolean(edge.label);
		const hasCollapsed = (edge.collapsedBindings?.length ?? 0) > 0;
		if (
			edge.insertAnchor?.kind === 'intoSlot' &&
			edge.insertAnchor.containerNodeId === edge.from &&
			edge.insertAnchor.slot
		) {
			const key = `${edge.from}\u0000${edge.insertAnchor.slot}`;
			const prev = slotEntryRequirements.get(key);
			slotEntryRequirements.set(key, {
				hasLabel: (prev?.hasLabel ?? false) || hasLabel,
				hasCollapsed: (prev?.hasCollapsed ?? false) || hasCollapsed
			});
		}
		const toNode = nodeMap.get(edge.to);
		if (toNode && isBoxContainer(toNode) && edge.kind === 'join') {
			const slot = resolveSlotForJoin(edge.from, edge.to);
			if (slot) {
				const key = `${edge.to}\u0000${slot}`;
				const prev = slotExitRequirements.get(key);
				slotExitRequirements.set(key, {
					hasLabel: (prev?.hasLabel ?? false) || hasLabel,
					hasCollapsed: (prev?.hasCollapsed ?? false) || hasCollapsed
				});
			}
		}
	}

	const getPopulatedSlotClearance = (containerId: string, slot: string): SlotEdgeClearance => {
		const key = `${containerId}\u0000${slot}`;
		const entry = slotEntryRequirements.get(key);
		const exit = slotExitRequirements.get(key);

		let top = 60;
		if (entry?.hasLabel && entry?.hasCollapsed) {
			top = 88;
		} else if (entry?.hasLabel || entry?.hasCollapsed) {
			top = 60;
		}

		let bottom = 52;
		if (exit?.hasLabel && exit?.hasCollapsed) {
			bottom = 88;
		} else if (exit?.hasLabel || exit?.hasCollapsed) {
			bottom = 60;
		}

		return { top, bottom };
	};

	const branchLaneOffsets: BranchLaneOffset[] = [];
	const scopeIndex = new Map<string, FlowNode[]>();
	for (const n of view.nodes) {
		const key = `${n.parentId ?? ''}\u0000${n.slot ?? ''}`;
		const list = scopeIndex.get(key);
		if (list) {
			list.push(n);
		} else {
			scopeIndex.set(key, [n]);
		}
	}

	const getScopeNodes = (parentId: string | null, slot: string | null): FlowNode[] => {
		return scopeIndex.get(`${parentId ?? ''}\u0000${slot ?? ''}`) ?? [];
	};

	const layoutContainer = (node: FlowNode, scopeVisualParentId: string | undefined): LayoutBox => {
		if (node.collapsed) {
			const { width, height } = COLLAPSED_CONTAINER_SIZE;
			return {
				width,
				height,
				spineX: width / 2,
				leadingKind: node.kind,
				trailingKind: node.kind,
				placements: [
					{
						flowNode: node,
						relX: 0,
						relY: 0,
						width,
						height,
						visualParentId: scopeVisualParentId,
						collapsedStepCount: countDescendants(node.id)
					}
				]
			};
		}

		if (node.kind === 'Split' || node.kind === 'Loop') {
			const bodyBox = layoutScope(node.id, 'body', node.id);
			const isEmpty = bodyBox.placements.length === 0;
			const half = Math.max(120, bodyBox.spineX, bodyBox.width - bodyBox.spineX);
			const contentW = half * 2;
			const clearance = isEmpty
				? { top: 0, bottom: 0 }
				: getPopulatedSlotClearance(node.id, 'body');
			const slotTopY = isEmpty
				? opts.containerHeaderHeight + opts.containerPadTop - 4
				: opts.containerHeaderHeight + 4;
			const bodyOffsetY = isEmpty
				? opts.containerHeaderHeight + opts.containerPadTop
				: slotTopY + clearance.top;
			const contentH = Math.max(opts.emptySlotHeight, bodyBox.height);
			const slotBottomY = isEmpty
				? bodyOffsetY + contentH + 4
				: bodyOffsetY + bodyBox.height + clearance.bottom;
			const width = opts.containerPadX * 2 + contentW;
			const height = isEmpty
				? opts.containerHeaderHeight + opts.containerPadTop + contentH + opts.containerPadBottom
				: slotBottomY + opts.containerPadBottom;
			const spineX = width / 2;
			const bodyOffsetX = spineX - bodyBox.spineX;

			shiftScopePlacements(bodyBox.placements, node.id, bodyOffsetX, bodyOffsetY);

			const slotHandles: SlotHandleLayout[] = [
				{
					slot: 'body',
					label: 'body',
					x: spineX,
					topY: slotTopY,
					bottomY: slotBottomY,
					width: contentW,
					height: isEmpty ? contentH : slotBottomY - slotTopY,
					kind: 'body',
					isEmpty,
					hasSelfEdge: hasControlSelfEdge(node.id, 'body'),
					slotReturn: node.slotReturns?.['body']
				}
			];

			return {
				width,
				height,
				spineX,
				leadingKind: node.kind,
				trailingKind: node.kind,
				placements: [
					{
						flowNode: node,
						relX: 0,
						relY: 0,
						width,
						height,
						visualParentId: scopeVisualParentId,
						slotHandles
					},
					...bodyBox.placements
				]
			};
		}

		if (node.kind === 'Parallel') {
			const branches = node.detail.kind === 'parallel' ? (node.detail.branches ?? []) : [];
			const laneItems = branches.map((br) => {
				const slot = `branch:${br.name}`;
				const box = layoutScope(node.id, slot, node.id);
				const isEmpty = box.placements.length === 0;
				const laneW = Math.max(opts.emptySlotWidth, box.width);
				const clearance = isEmpty
					? { top: 0, bottom: 0 }
					: getPopulatedSlotClearance(node.id, slot);
				return { br, slot, box, isEmpty, laneW, clearance };
			});

			const hasPopulatedLane = laneItems.some((item) => !item.isEmpty);
			const lanesTopY = opts.containerHeaderHeight + opts.containerPadTop;
			const laneBodyTopY = lanesTopY + opts.slotHeaderHeight;
			const populatedTopOffset = 2;
			const maxTopClearance = hasPopulatedLane
				? laneItems.reduce(
						(acc, item) => (item.isEmpty ? acc : Math.max(acc, item.clearance.top)),
						0
					)
				: 0;
			const populatedFirstChildY = laneBodyTopY + populatedTopOffset + maxTopClearance;
			const maxLaneBottomRelY = laneItems.reduce((acc, item) => {
				if (item.isEmpty) {
					return Math.max(acc, laneBodyTopY + opts.emptySlotHeight);
				}
				return Math.max(acc, populatedFirstChildY + item.box.height + item.clearance.bottom);
			}, laneBodyTopY + opts.emptySlotHeight);
			const maxLaneH = maxLaneBottomRelY - laneBodyTopY;

			let curX = opts.containerPadX;
			const childPlacements: Placement[] = [];
			const slotHandles: SlotHandleLayout[] = [];

			for (const item of laneItems) {
				const boxOffsetX = curX + (item.laneW - item.box.width) / 2;
				const laneSpineX = item.isEmpty ? curX + item.laneW / 2 : boxOffsetX + item.box.spineX;
				const childOffsetY = item.isEmpty ? laneBodyTopY : populatedFirstChildY;
				shiftScopePlacements(item.box.placements, node.id, boxOffsetX, childOffsetY);
				childPlacements.push(...item.box.placements);

				slotHandles.push({
					slot: item.slot,
					label: sentenceCase(item.br.name) || item.br.name,
					x: laneSpineX,
					topY: item.isEmpty ? laneBodyTopY - 4 : laneBodyTopY + populatedTopOffset,
					bottomY: item.isEmpty ? laneBodyTopY + maxLaneH + 4 : maxLaneBottomRelY,
					width: item.laneW,
					height: maxLaneH,
					kind: 'branch',
					isEmpty: item.isEmpty,
					hasSelfEdge: hasControlSelfEdge(node.id, item.slot),
					slotReturn: node.slotReturns?.[item.slot],
					frameX: curX,
					frameY: lanesTopY,
					frameWidth: item.laneW,
					frameHeight: opts.slotHeaderHeight + maxLaneH
				});

				curX += item.laneW + opts.branchGutter;
			}

			const contentRight =
				laneItems.length > 0 ? curX - opts.branchGutter : opts.containerPadX + 232;
			const width = Math.max(280, contentRight + opts.containerPadX);
			const height = laneBodyTopY + maxLaneH + 16 + opts.parallelJoinBarHeight;

			return {
				width,
				height,
				spineX: width / 2,
				leadingKind: node.kind,
				trailingKind: node.kind,
				placements: [
					{
						flowNode: node,
						relX: 0,
						relY: 0,
						width,
						height,
						visualParentId: scopeVisualParentId,
						slotHandles
					},
					...childPlacements
				]
			};
		}

		if (node.kind === 'Try') {
			const detail = node.detail.kind === 'try' ? node.detail : undefined;
			const bodyBox = layoutScope(node.id, 'body', node.id);
			const bodyEmpty = bodyBox.placements.length === 0;
			const bodyW = Math.max(280, bodyBox.width);
			const bodyClearance = bodyEmpty
				? { top: 0, bottom: 0 }
				: getPopulatedSlotClearance(node.id, 'body');

			const catchArms = detail?.catchArms ?? [];
			const catchDefs: Array<{ slot: string; label: string }> = catchArms.map((arm, idx) => ({
				slot: `catch:${idx}`,
				label: catchWords(arm.condExpr, false, catchArms.length)
			}));
			if (detail?.hasElse) {
				catchDefs.push({
					slot: 'catch:else',
					label: catchWords(undefined, true, catchArms.length)
				});
			}

			const catchItems = catchDefs.map((def) => {
				const box = layoutScope(node.id, def.slot, node.id);
				const isEmpty = box.placements.length === 0;
				const colW = Math.max(200, box.width);
				const clearance = isEmpty
					? { top: 0, bottom: 0 }
					: getPopulatedSlotClearance(node.id, def.slot);
				return { ...def, box, isEmpty, colW, clearance };
			});

			const hasPopulatedCol = !bodyEmpty || catchItems.some((item) => !item.isEmpty);
			const lanesTopY = opts.containerHeaderHeight + opts.containerPadTop;
			const laneBodyTopY = lanesTopY + opts.slotHeaderHeight;
			const populatedTopOffset = 2;
			const maxTopClearance = hasPopulatedCol
				? Math.max(
						bodyEmpty ? 0 : bodyClearance.top,
						...catchItems.map((item) => (item.isEmpty ? 0 : item.clearance.top))
					)
				: 0;
			const populatedFirstChildY = laneBodyTopY + populatedTopOffset + maxTopClearance;

			const bodyBottomRelY = bodyEmpty
				? laneBodyTopY + opts.emptySlotHeight
				: populatedFirstChildY + bodyBox.height + bodyClearance.bottom;
			const maxColBottomRelY = catchItems.reduce(
				(acc, item) => {
					if (item.isEmpty) {
						return Math.max(acc, laneBodyTopY + opts.emptySlotHeight);
					}
					return Math.max(acc, populatedFirstChildY + item.box.height + item.clearance.bottom);
				},
				Math.max(laneBodyTopY + opts.emptySlotHeight, bodyBottomRelY)
			);
			const maxColH = maxColBottomRelY - laneBodyTopY;

			const bodyOffsetX = opts.containerPadX + (bodyW - bodyBox.width) / 2;
			const bodySpineX = bodyEmpty ? opts.containerPadX + bodyW / 2 : bodyOffsetX + bodyBox.spineX;
			const bodyChildOffsetY = bodyEmpty ? laneBodyTopY : populatedFirstChildY;
			shiftScopePlacements(bodyBox.placements, node.id, bodyOffsetX, bodyChildOffsetY);

			const childPlacements: Placement[] = [...bodyBox.placements];
			const slotHandles: SlotHandleLayout[] = [
				{
					slot: 'body',
					label: 'Steps',
					x: bodySpineX,
					topY: bodyEmpty ? laneBodyTopY - 4 : laneBodyTopY + populatedTopOffset,
					bottomY: bodyEmpty ? laneBodyTopY + maxColH + 4 : maxColBottomRelY,
					width: bodyW,
					height: maxColH,
					kind: 'body',
					isEmpty: bodyEmpty,
					hasSelfEdge: hasControlSelfEdge(node.id, 'body'),
					slotReturn: node.slotReturns?.['body'],
					frameX: opts.containerPadX,
					frameY: lanesTopY,
					frameWidth: bodyW,
					frameHeight: opts.slotHeaderHeight + maxColH
				}
			];

			let curX = opts.containerPadX + bodyW;
			if (catchItems.length > 0) {
				curX += TRY_CATCH_GUTTER;
				for (let i = 0; i < catchItems.length; i++) {
					const item = catchItems[i];
					const colOffsetX = curX + (item.colW - item.box.width) / 2;
					const colSpineX = item.isEmpty ? curX + item.colW / 2 : colOffsetX + item.box.spineX;
					const colChildOffsetY = item.isEmpty ? laneBodyTopY : populatedFirstChildY;
					shiftScopePlacements(item.box.placements, node.id, colOffsetX, colChildOffsetY);
					childPlacements.push(...item.box.placements);

					slotHandles.push({
						slot: item.slot,
						label: item.label,
						x: colSpineX,
						topY: item.isEmpty ? laneBodyTopY - 4 : laneBodyTopY + populatedTopOffset,
						bottomY: item.isEmpty ? laneBodyTopY + maxColH + 4 : maxColBottomRelY,
						width: item.colW,
						height: maxColH,
						kind: 'catch',
						isEmpty: item.isEmpty,
						hasSelfEdge: hasControlSelfEdge(node.id, item.slot),
						slotReturn: node.slotReturns?.[item.slot],
						frameX: curX,
						frameY: lanesTopY,
						frameWidth: item.colW,
						frameHeight: opts.slotHeaderHeight + maxColH
					});

					curX += item.colW + (i < catchItems.length - 1 ? TRY_CATCH_COL_GUTTER : 0);
				}
			}

			const width = curX + opts.containerPadX;
			const height = laneBodyTopY + maxColH + opts.containerPadBottom;

			return {
				width,
				height,
				spineX: width / 2,
				leadingKind: node.kind,
				trailingKind: node.kind,
				placements: [
					{
						flowNode: node,
						relX: 0,
						relY: 0,
						width,
						height,
						visualParentId: scopeVisualParentId,
						slotHandles
					},
					...childPlacements
				]
			};
		}

		// WaitForSignal with :on-wait container side-frame
		const onWaitBox = layoutScope(node.id, 'on-wait', node.id);
		const onWaitEmpty = onWaitBox.placements.length === 0;
		const innerW = Math.max(200, onWaitBox.width);
		const clearance = onWaitEmpty
			? { top: 0, bottom: 0 }
			: getPopulatedSlotClearance(node.id, 'on-wait');
		const framePad = 16;
		const frameW = innerW + framePad * 2;
		const frameX = opts.containerPadX + WAIT_CARD_WIDTH + 32;
		const frameY = opts.containerPadTop;
		const slotBodyX = frameX + framePad + (innerW - onWaitBox.width) / 2;
		const slotBodyY = frameY + opts.slotHeaderHeight;
		const slotTopY = onWaitEmpty ? slotBodyY - 4 : slotBodyY + 2;
		const firstChildY = onWaitEmpty ? slotBodyY : slotTopY + clearance.top;
		const slotBottomY = onWaitEmpty
			? slotBodyY + opts.emptySlotHeight + 4
			: firstChildY + onWaitBox.height + clearance.bottom;
		const innerH = onWaitEmpty
			? opts.emptySlotHeight
			: Math.max(opts.emptySlotHeight, slotBottomY - slotBodyY);
		const frameH = opts.slotHeaderHeight + innerH + framePad;
		const contentH = Math.max(WAIT_CARD_HEIGHT, frameH);
		const onWaitSpineX = onWaitEmpty ? frameX + frameW / 2 : slotBodyX + onWaitBox.spineX;

		shiftScopePlacements(onWaitBox.placements, node.id, slotBodyX, firstChildY);

		const signalVar =
			node.detail.kind === 'waitForSignal' ? node.detail.onWaitSignalVar : undefined;
		const slotLabel = branchWords('on-wait');
		const width = frameX + frameW + opts.containerPadX;
		const height = opts.containerPadTop + contentH + opts.containerPadBottom;

		const slotHandles: SlotHandleLayout[] = [
			{
				slot: 'on-wait',
				label: slotLabel,
				x: onWaitSpineX,
				topY: slotTopY,
				bottomY: slotBottomY,
				width: innerW,
				height: innerH,
				kind: 'onWait',
				isEmpty: onWaitEmpty,
				hasSelfEdge: hasControlSelfEdge(node.id, 'on-wait'),
				slotReturn: node.slotReturns?.['on-wait'],
				frameX,
				frameY,
				frameWidth: frameW,
				frameHeight: frameH
			}
		];

		return {
			width,
			height,
			spineX: width / 2,
			leadingKind: node.kind,
			trailingKind: node.kind,
			placements: [
				{
					flowNode: node,
					relX: 0,
					relY: 0,
					width,
					height,
					visualParentId: scopeVisualParentId,
					slotHandles,
					onWaitSignalVar: signalVar
				},
				...onWaitBox.placements
			]
		};
	};

	const layoutBranch = (
		branchNode: FlowNode,
		mergeNode: FlowNode | undefined,
		scopeVisualParentId: string | undefined
	): LayoutBox => {
		const armSlots = getBranchArmSlots(branchNode);
		const armBoxes = armSlots.map((slot) => {
			const box = layoutScope(branchNode.id, slot, scopeVisualParentId);
			const isEmpty = box.placements.length === 0;
			return {
				slot,
				box,
				width: isEmpty ? opts.emptySlotWidth : box.width,
				height: isEmpty ? opts.emptySlotHeight : box.height,
				spineX: isEmpty ? opts.emptySlotWidth / 2 : box.spineX
			};
		});

		const headerSize = getLeafDimensions(branchNode);
		const branchOutgoingEdges = view.edges.filter(
			(edge) => edge.from === branchNode.id && edge.from !== edge.to
		);
		const hasBranchEntryLabelAndCollapsed = branchOutgoingEdges.some(
			(edge) => Boolean(edge.label) && (edge.collapsedBindings?.length ?? 0) > 0
		);
		const hasBranchEntryCollapsed = branchOutgoingEdges.some(
			(edge) => (edge.collapsedBindings?.length ?? 0) > 0
		);
		const effectiveBranchTopGap = hasBranchEntryLabelAndCollapsed
			? Math.max(opts.branchTopGap, 88)
			: hasBranchEntryCollapsed
				? Math.max(opts.branchTopGap, 60)
				: opts.branchTopGap;

		const mergeIncomingEdges = mergeNode
			? view.edges.filter((edge) => edge.to === mergeNode.id && edge.from !== edge.to)
			: [];
		const hasMergeLabelAndCollapsed = mergeIncomingEdges.some(
			(edge) => Boolean(edge.label) && (edge.collapsedBindings?.length ?? 0) > 0
		);
		const hasMergeCollapsed = mergeIncomingEdges.some(
			(edge) => (edge.collapsedBindings?.length ?? 0) > 0
		);
		const effectiveMergeTopGap = hasMergeLabelAndCollapsed
			? Math.max(opts.mergeTopGap, 88)
			: hasMergeCollapsed
				? Math.max(opts.mergeTopGap, 60)
				: opts.mergeTopGap;

		const hasDirectToMergeLabelAndCollapsed = mergeNode
			? view.edges.some(
					(edge) =>
						edge.from === branchNode.id &&
						edge.to === mergeNode.id &&
						Boolean(edge.label) &&
						(edge.collapsedBindings?.length ?? 0) > 0
				)
			: false;

		let totalArmsW = 0;
		let maxArmH = opts.emptySlotHeight;
		for (let i = 0; i < armBoxes.length; i++) {
			totalArmsW += armBoxes[i].width;
			if (i > 0) totalArmsW += opts.branchGutter;
			if (armBoxes[i].height > maxArmH) maxArmH = armBoxes[i].height;
		}
		if (armBoxes.length === 0) {
			totalArmsW = opts.emptySlotWidth;
		}
		const effectiveArmsH = hasDirectToMergeLabelAndCollapsed ? Math.max(maxArmH, 88) : maxArmH;

		const blockWidth = Math.max(headerSize.width, totalArmsW);
		const armsStartX = (blockWidth - totalArmsW) / 2;
		const armsCenterX = armsStartX + totalArmsW / 2;
		const blockSpineX = armsCenterX;
		const headerX = blockSpineX - headerSize.width / 2;
		const armsTopY = headerSize.height + effectiveBranchTopGap;

		const placements: Placement[] = [
			{
				flowNode: branchNode,
				relX: headerX,
				relY: 0,
				width: headerSize.width,
				height: headerSize.height,
				visualParentId: scopeVisualParentId
			}
		];

		let curArmX = armsStartX;
		for (const arm of armBoxes) {
			const armLaneCenterX = curArmX + arm.spineX;
			branchLaneOffsets.push({
				branchId: branchNode.id,
				slot: arm.slot,
				deltaFromHeaderCenter: armLaneCenterX - blockSpineX
			});
			shiftScopePlacements(arm.box.placements, scopeVisualParentId, curArmX, armsTopY);
			placements.push(...arm.box.placements);
			curArmX += arm.width + opts.branchGutter;
		}

		let totalHeight = armsTopY + effectiveArmsH;
		let trailingKind: FlowNode['kind'] = branchNode.kind;
		if (mergeNode) {
			const mergeSize = getLeafDimensions(mergeNode);
			const mergeY = armsTopY + effectiveArmsH + effectiveMergeTopGap;
			const mergeX = blockSpineX - mergeSize.width / 2;
			placements.push({
				flowNode: mergeNode,
				relX: mergeX,
				relY: mergeY,
				width: mergeSize.width,
				height: mergeSize.height,
				visualParentId: scopeVisualParentId
			});
			totalHeight = mergeY + mergeSize.height;
			trailingKind = mergeNode.kind;
		}

		return {
			width: blockWidth,
			height: totalHeight,
			spineX: blockSpineX,
			placements,
			leadingKind: branchNode.kind,
			trailingKind
		};
	};

	const layoutScope = (
		parentId: string | null,
		slot: string | null,
		scopeVisualParentId: string | undefined
	): LayoutBox => {
		const scopeNodes = getScopeNodes(parentId, slot);
		if (scopeNodes.length === 0) {
			return { width: 0, height: 0, spineX: 0, placements: [] };
		}

		const claimedMergeIds = new Set<string>();
		const itemBoxes: LayoutBox[] = [];

		for (let i = 0; i < scopeNodes.length; i++) {
			const node = scopeNodes[i];
			if (node.kind === 'Merge' && claimedMergeIds.has(node.id)) {
				continue;
			}

			if (node.kind === 'If' || node.kind === 'Cond' || node.kind === 'Case') {
				let mergeNode: FlowNode | undefined;
				for (let j = i + 1; j < scopeNodes.length; j++) {
					const candidate = scopeNodes[j];
					if (
						candidate.kind === 'Merge' &&
						candidate.detail.kind === 'merge' &&
						candidate.detail.branchOwnerId === node.id
					) {
						mergeNode = candidate;
						claimedMergeIds.add(candidate.id);
						break;
					}
				}
				itemBoxes.push(withNoteGutter(node, layoutBranch(node, mergeNode, scopeVisualParentId)));
				continue;
			}

			if (isBoxContainer(node)) {
				itemBoxes.push(withNoteGutter(node, layoutContainer(node, scopeVisualParentId)));
				continue;
			}

			const size = getLeafDimensions(node);
			itemBoxes.push({
				width: size.width + noteGutter(node),
				height: size.height,
				spineX: size.width / 2,
				leadingKind: node.kind,
				trailingKind: node.kind,
				placements: [
					{
						flowNode: node,
						relX: 0,
						relY: 0,
						width: size.width,
						height: size.height,
						visualParentId: scopeVisualParentId
					}
				]
			});
		}

		if (itemBoxes.length === 0) {
			return { width: 0, height: 0, spineX: 0, placements: [] };
		}

		let maxLeft = 0;
		let maxRight = 0;
		for (const box of itemBoxes) {
			if (box.spineX > maxLeft) maxLeft = box.spineX;
			const right = box.width - box.spineX;
			if (right > maxRight) maxRight = right;
		}

		const spineX = maxLeft;
		const totalWidth = maxLeft + maxRight;
		const placements: Placement[] = [];
		let curY = 0;

		for (let i = 0; i < itemBoxes.length; i++) {
			const box = itemBoxes[i];
			if (i > 0) {
				const prev = itemBoxes[i - 1];
				const usesBindingGap = prev.trailingKind === 'Binding' || box.leadingKind === 'Binding';
				curY += usesBindingGap ? opts.bindingGap : opts.verticalGap;
			}
			const dx = spineX - box.spineX;
			shiftScopePlacements(box.placements, scopeVisualParentId, dx, curY);
			placements.push(...box.placements);
			curY += box.height;
		}

		return {
			width: totalWidth,
			height: curY,
			spineX,
			placements,
			leadingKind: itemBoxes[0].leadingKind,
			trailingKind: itemBoxes[itemBoxes.length - 1].trailingKind
		};
	};

	const rootBox = layoutScope(null, null, undefined);

	// Order parent containers before child nodes so SvelteFlow never sees out-of-order subflows.
	const placementById = new Map<string, Placement>();
	for (const p of rootBox.placements) {
		placementById.set(p.flowNode.id, p);
	}
	const orderedPlacements: Placement[] = [];
	const visitedPlacementIds = new Set<string>();
	const visitPlacement = (p: Placement): void => {
		if (visitedPlacementIds.has(p.flowNode.id)) return;
		visitedPlacementIds.add(p.flowNode.id);
		if (p.visualParentId) {
			const parentPlacement = placementById.get(p.visualParentId);
			if (parentPlacement) {
				visitPlacement(parentPlacement);
			}
		}
		orderedPlacements.push(p);
	};
	for (const p of rootBox.placements) {
		visitPlacement(p);
	}

	const startInputs = workflowInputNames(view);
	const workflowOutputs = workflowOutputNames(view);
	const flowNodes: StudioFlowNode[] = orderedPlacements.map((p) => {
		const nodeType = getStudioNodeType(p.flowNode);
		const zIndex = nodeType === 'containerBox' ? 0 : 10;
		return {
			id: p.flowNode.id,
			type: nodeType,
			position: { x: p.relX, y: p.relY },
			width: p.width,
			height: p.height,
			parentId: p.visualParentId,
			draggable: false,
			selectable: true,
			connectable: false,
			zIndex,
			data: {
				flowNode: p.flowNode,
				...(p.collapsedStepCount !== undefined ? { collapsedStepCount: p.collapsedStepCount } : {}),
				...(p.slotHandles !== undefined ? { slotHandles: p.slotHandles } : {}),
				...(p.onWaitSignalVar !== undefined ? { onWaitSignalVar: p.onWaitSignalVar } : {}),
				...(p.flowNode.kind === 'Start' ? { startInputs } : {}),
				...(p.flowNode.kind === 'Finish' ? { workflowOutputs } : {}),
				...(!opts.showNotes && noteOf(p.flowNode) ? { noteHidden: true } : {})
			}
		};
	});

	const absRects = getAbsoluteNodeRects(flowNodes);

	// Note cards: annotations beside their node, never flow nodes (no edges, no spine slot).
	if (opts.showNotes) {
		for (const p of orderedPlacements) {
			const text = noteOf(p.flowNode);
			const rect = text ? absRects.get(p.flowNode.id) : undefined;
			if (!text || !rect) continue;
			// The gutter spans a container's whole height; beside a branch header the card stops
			// at the header (its arms' edges fan out below); elsewhere it may use the gap below.
			const nodeType = getStudioNodeType(p.flowNode);
			const maxHeight =
				nodeType === 'containerBox' || nodeType === 'branchHeader'
					? rect.height
					: rect.height + opts.bindingGap - 8;
			flowNodes.push({
				id: noteCardId(p.flowNode.id),
				type: 'noteCard',
				position: { x: rect.x + rect.width + NOTE_GAP, y: rect.y },
				width: NOTE_WIDTH,
				height: Math.min(noteHeight(text), maxHeight),
				draggable: false,
				selectable: true,
				connectable: false,
				zIndex: 5,
				data: { noteText: text, noteForId: p.flowNode.id }
			});
		}
	}

	// Compute branch lane absolute X map from branch header center + delta.
	const branchLaneAbsX = new Map<string, number>();
	for (const offset of branchLaneOffsets) {
		const headerRect = absRects.get(offset.branchId);
		if (!headerRect) continue;
		const headerCenterX = headerRect.x + headerRect.width / 2;
		branchLaneAbsX.set(
			`${offset.branchId}\u0000${offset.slot}`,
			headerCenterX + offset.deltaFromHeaderCenter
		);
	}

	const visibleNodeIds = new Set(flowNodes.map((n) => n.id));
	const flowEdges: StudioFlowEdge[] = [];

	// Control edges
	for (const edge of view.edges) {
		const isSelfEdge = edge.from === edge.to;
		if (isSelfEdge) {
			const containerNode = nodeMap.get(edge.from);
			if (!containerNode || !isBoxContainer(containerNode) || Boolean(containerNode.collapsed)) {
				continue;
			}
			if (!visibleNodeIds.has(edge.from) || isNodeHiddenByCollapse(edge.from)) {
				continue;
			}
			const slot = edge.insertAnchor?.kind === 'intoSlot' ? edge.insertAnchor.slot : 'body';
			flowEdges.push({
				id: edge.id,
				source: edge.from,
				target: edge.to,
				sourceHandle: `slot-out:${slot}`,
				targetHandle: `slot-join:${slot}`,
				type: 'controlPlus',
				selectable: false,
				zIndex: 50,
				data: {
					kind: 'control',
					flowEdge: edge,
					edgeKind: edge.kind,
					// The column header names the way.
					label: undefined,
					collapsedBindings: edge.collapsedBindings ?? [],
					insertAnchor: edge.insertAnchor,
					isSelfEdge: true
				}
			});
			continue;
		}

		if (isNodeHiddenByCollapse(edge.from) || isNodeHiddenByCollapse(edge.to)) {
			continue;
		}
		if (!visibleNodeIds.has(edge.from) || !visibleNodeIds.has(edge.to)) {
			continue;
		}

		const fromNode = nodeMap.get(edge.from);
		const toNode = nodeMap.get(edge.to);

		let sourceHandle = 'out';
		if (
			fromNode &&
			isBoxContainer(fromNode) &&
			!fromNode.collapsed &&
			edge.insertAnchor?.kind === 'intoSlot' &&
			edge.insertAnchor.containerNodeId === fromNode.id
		) {
			sourceHandle = `slot-out:${edge.insertAnchor.slot}`;
		}

		let targetHandle = 'in';
		if (toNode && isBoxContainer(toNode) && !toNode.collapsed && edge.kind === 'join') {
			const joinSlot = resolveSlotForJoin(edge.from, toNode.id);
			if (joinSlot) {
				targetHandle = `slot-join:${joinSlot}`;
			}
		}

		let routeViaX: number | undefined;
		if (
			edge.insertAnchor?.kind === 'intoSlot' &&
			(fromNode?.kind === 'If' || fromNode?.kind === 'Cond' || fromNode?.kind === 'Case') &&
			edge.insertAnchor.containerNodeId === fromNode.id
		) {
			routeViaX = branchLaneAbsX.get(`${fromNode.id}\u0000${edge.insertAnchor.slot}`);
		} else if (toNode?.kind === 'Merge' && fromNode) {
			// Check if `fromNode` sits inside a branch arm belonging to `toNode`'s owner.
			const branchOwnerId =
				toNode.detail.kind === 'merge' ? toNode.detail.branchOwnerId : undefined;
			if (branchOwnerId) {
				const visited = new Set<string>();
				let cur: FlowNode | undefined = fromNode;
				while (cur && !visited.has(cur.id)) {
					visited.add(cur.id);
					if (cur.parentId === branchOwnerId && cur.slot) {
						routeViaX = branchLaneAbsX.get(`${branchOwnerId}\u0000${cur.slot}`);
						break;
					}
					cur = cur.parentId ? nodeMap.get(cur.parentId) : undefined;
				}
			}
		}

		// The way's pill, in words: Yes / No, "1 · when …", Otherwise. A way into a container's
		// column carries none: the column's own header names it.
		const pill = sourceHandle.startsWith('slot-out:') ? undefined : branchPillWords(edge, fromNode);

		flowEdges.push({
			id: edge.id,
			source: edge.from,
			target: edge.to,
			sourceHandle,
			targetHandle,
			type: 'controlPlus',
			selectable: false,
			zIndex: 50,
			data: {
				kind: 'control',
				flowEdge: edge,
				edgeKind: edge.kind,
				label: pill,
				collapsedBindings: edge.collapsedBindings ?? [],
				insertAnchor: edge.insertAnchor,
				...(routeViaX !== undefined ? { routeViaX } : {})
			}
		});
	}

	// Data-flow edges (collapsed containers remap endpoints to nearest visible ancestor; intra-container loops drop)
	const seenDfKeys = new Set<string>();
	let dfLaneIdx = 0;
	for (const df of view.dataFlowEdges ?? []) {
		const source = resolveVisibleAncestor(df.fromNodeId);
		const target = resolveVisibleAncestor(df.toNodeId);
		if (source === target) continue;
		if (!visibleNodeIds.has(source) || !visibleNodeIds.has(target)) continue;
		const dedupKey = `${source}\u0000${target}\u0000${df.binding}\u0000${df.kind}\u0000${Boolean(df.transitive)}`;
		if (seenDfKeys.has(dedupKey)) continue;
		seenDfKeys.add(dedupKey);

		const remappedDf: RustDataFlowEdge =
			source === df.fromNodeId && target === df.toNodeId
				? df
				: { ...df, fromNodeId: source, toNodeId: target };

		flowEdges.push({
			id: `df:${remappedDf.id}:${dfLaneIdx}`,
			source,
			target,
			sourceHandle: 'df-out',
			targetHandle: 'df-in',
			type: 'dataflow',
			class: 'studio-dataflow-edge',
			selectable: false,
			zIndex: 2000,
			data: {
				kind: 'dataflow',
				dataFlow: remappedDf,
				laneIndex: dfLaneIdx++,
				direction: 'upstream',
				dimmed: false
			}
		});
	}

	return {
		nodes: flowNodes,
		edges: flowEdges
	};
}
