// First-open viewport for the Studio canvas: fit with padding, but never below a readable zoom;
// when the graph does not fit at that zoom, show its top, centred on the main line.
import { getAbsoluteNodeRects, type StudioFlowNode } from '../layout';
import type { Viewport } from '../types';

export type Bounds = { x: number; y: number; width: number; height: number };

export type FitOptions = {
	/** Space kept between the graph and the canvas edge, in screen px. */
	padding?: number;
	/** Never open below this zoom: text stays readable (~0.8). */
	minZoom?: number;
	/** Never open above this zoom. */
	maxZoom?: number;
};

export const DEFAULT_FIT: Required<FitOptions> = { padding: 48, minZoom: 0.8, maxZoom: 1 };

/**
 * The viewport that shows `bounds` in a `paneWidth` × `paneHeight` canvas:
 * - zoom fits the whole graph, clamped to [minZoom, maxZoom];
 * - horizontally, the main line (`spineX`, in flow coordinates) sits in the middle, nudged only
 *   as far as needed to keep a graph that fits fully in view; a graph wider than the canvas
 *   stays centred on its main line;
 * - vertically, the top of the graph sits `padding` below the canvas top, so Starts is always
 *   in view and the graph reads from the top down.
 */
export function fitViewport(
	bounds: Bounds,
	paneWidth: number,
	paneHeight: number,
	spineX?: number,
	options: FitOptions = {}
): Viewport {
	const { padding, minZoom, maxZoom } = { ...DEFAULT_FIT, ...options };
	if (paneWidth <= 0 || paneHeight <= 0 || bounds.width <= 0 || bounds.height <= 0) {
		return { x: 0, y: 0, zoom: 1 };
	}
	const availW = Math.max(1, paneWidth - padding * 2);
	const availH = Math.max(1, paneHeight - padding * 2);
	const fit = Math.min(availW / bounds.width, availH / bounds.height);
	const zoom = Math.min(maxZoom, Math.max(minZoom, fit));

	const spine = spineX ?? bounds.x + bounds.width / 2;
	let x = paneWidth / 2 - spine * zoom;
	if (bounds.width * zoom <= availW) {
		// Keep the whole width in view: the left edge at or right of `padding`, the right edge at
		// or left of `paneWidth - padding`.
		const lo = padding - bounds.x * zoom;
		const hi = paneWidth - padding - (bounds.x + bounds.width) * zoom;
		x = Math.max(lo, Math.min(hi, x));
	}

	const y = padding - bounds.y * zoom;

	return { x, y, zoom };
}

/** The laid-out graph's extent and its main line (the centre of Starts), in flow coordinates. */
export function graphExtent(nodes: StudioFlowNode[]): { bounds: Bounds | null; spineX?: number } {
	if (nodes.length === 0) return { bounds: null };
	const rects = getAbsoluteNodeRects(nodes);
	let minX = Infinity;
	let minY = Infinity;
	let maxX = -Infinity;
	let maxY = -Infinity;
	for (const r of rects.values()) {
		minX = Math.min(minX, r.x);
		minY = Math.min(minY, r.y);
		maxX = Math.max(maxX, r.x + r.width);
		maxY = Math.max(maxY, r.y + r.height);
	}
	if (!Number.isFinite(minX)) return { bounds: null };
	const root =
		nodes.find((n) => n.data.flowNode?.kind === 'Start') ??
		nodes.find((n) => !n.parentId && n.type !== 'noteCard');
	const rootRect = root ? rects.get(root.id) : undefined;
	return {
		bounds: { x: minX, y: minY, width: maxX - minX, height: maxY - minY },
		spineX: rootRect ? rootRect.x + rootRect.width / 2 : undefined
	};
}
