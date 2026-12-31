// Where a popover goes next to a viewport point (the step picker at its "+", the step menu at
// the cursor): kept inside the viewport, flipped to the other side when an edge is too close.

export interface PopoverPoint {
	x: number;
	y: number;
}

export interface PopoverSize {
	width: number;
	height: number;
}

export interface PopoverPlacement {
	left: number;
	top: number;
	/** Which side of the point the popover sits on ('center' when there is no point). */
	side: 'right' | 'left' | 'center';
	/** Whether it hangs below the point, sits above it, or had to be pushed inside the viewport. */
	vertical: 'below' | 'above' | 'clamped';
}

export interface PopoverPlacementOptions {
	/** Horizontal distance between the point and the popover's edge. */
	gap?: number;
	/** How far above the point the popover's top edge starts (and below it its bottom edge ends when flipped). */
	lead?: number;
	/** Space kept free at every viewport edge. */
	margin?: number;
}

function clamp(value: number, min: number, max: number): number {
	if (max < min) return min;
	return Math.min(Math.max(value, min), max);
}

/**
 * Where a popover goes next to a viewport point: to its right and hanging down, flipped to the
 * left / above when that edge of the viewport is too close, and always kept inside the viewport.
 * With no point it is centred horizontally near the top, like a dialog.
 */
export function placePopover(
	at: PopoverPoint | null | undefined,
	size: PopoverSize,
	viewport: PopoverSize,
	options: PopoverPlacementOptions = {}
): PopoverPlacement {
	const gap = options.gap ?? 12;
	const lead = options.lead ?? 16;
	const margin = options.margin ?? 8;
	const maxLeft = viewport.width - margin - size.width;
	const maxTop = viewport.height - margin - size.height;

	if (!at) {
		return {
			left: clamp((viewport.width - size.width) / 2, margin, maxLeft),
			top: clamp(Math.min(96, viewport.height * 0.12), margin, maxTop),
			side: 'center',
			vertical: 'below'
		};
	}

	let left: number;
	let side: PopoverPlacement['side'];
	const rightLeft = at.x + gap;
	const leftLeft = at.x - gap - size.width;
	if (rightLeft + size.width <= viewport.width - margin) {
		left = rightLeft;
		side = 'right';
	} else if (leftLeft >= margin) {
		left = leftLeft;
		side = 'left';
	} else {
		// Neither side fits: take the roomier one and keep it on screen.
		side = viewport.width - at.x >= at.x ? 'right' : 'left';
		left = clamp(side === 'right' ? rightLeft : leftLeft, margin, maxLeft);
	}

	let top: number;
	let vertical: PopoverPlacement['vertical'];
	const belowTop = Math.max(margin, at.y - lead);
	const aboveTop = at.y + lead - size.height;
	if (belowTop + size.height <= viewport.height - margin) {
		top = belowTop;
		vertical = 'below';
	} else if (aboveTop >= margin) {
		top = aboveTop;
		vertical = 'above';
	} else {
		top = clamp(maxTop, margin, maxTop);
		vertical = 'clamped';
	}

	return { left: Math.round(left), top: Math.round(top), side, vertical };
}
