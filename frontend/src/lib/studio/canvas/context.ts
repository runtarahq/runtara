import type { RunStep } from '#lib/api/types.js';
import type { NodeHorizonSummary } from '../horizon/horizon-words';
import type { CollapsedBindingSummary, DiagnosticView, InsertAnchor } from '../types';

export const STUDIO_CANVAS_ACTIONS_KEY = Symbol('runtara-studio-canvas-actions');

export interface StudioCanvasActionsContext {
	getReadonly: () => boolean;
	getSelectedNodeId: () => string | null;
	getHoveredNodeId: () => string | null;
	isNodeDimmed: (nodeId: string) => boolean;
	isNodeHighlighted: (nodeId: string) => boolean;
	hasActiveDataFlowFocus: () => boolean;
	getRunStep: (runtimeStepId?: string, altRuntimeStepIds?: string[]) => RunStep | undefined;
	/** A run on the canvas: whether it reached this node. Null outside a run. */
	getRunReach: (nodeId: string) => boolean | null;
	/** A run on the canvas: whether it went along this control line. Null outside a run. */
	getEdgeRunTaken: (edgeId: string) => boolean | null;
	/** Diagnostics linked to a specific canvas node (for error/warning badges on cards). */
	getNodeDiagnostics?: (nodeId: string) => DiagnosticView[];
	/** Optional snapshot-weight / wave-overlap summary when "Show snapshot weights" is on. */
	getNodeHorizon?: (nodeId: string) => NodeHorizonSummary | null;
	onSelectNode: (nodeId: string | null) => void;
	onNodeContextMenu: (nodeId: string, event: MouseEvent) => void;
	/** `at`: the clicked control's centre, in viewport (client) coordinates. */
	onInsertAt: (anchor: InsertAnchor, at?: { x: number; y: number }) => void;
	onToggleCollapse: (nodeId: string) => void;
	onInspectBinding: (binding: CollapsedBindingSummary) => void;
}

/** The centre of an element in viewport coordinates: where a picker for it should open. */
export function centreOf(el: Element | null | undefined): { x: number; y: number } | undefined {
	if (!el) return undefined;
	const r = el.getBoundingClientRect();
	return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
}
