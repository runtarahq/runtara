import type { DataFlowEdge } from '../../types';

export type DataFlowArc = { path: string; labelX: number; labelY: number; minX: number };

/**
 * A data-flow arc between two left-side handles: it leaves the producer to the left, bows out
 * left of both cards and enters the consumer from the left. Nothing is drawn right of the
 * cards' left edges, where notes sit. Lanes step the bow out so parallel arcs stay apart.
 */
export function dataFlowArc(
	sourceX: number,
	sourceY: number,
	targetX: number,
	targetY: number,
	laneIndex = 0
): DataFlowArc {
	const bow = 40 + (laneIndex % 4) * 16;
	const ctrlX = Math.min(sourceX, targetX) - bow;
	const path = `M ${sourceX} ${sourceY} C ${ctrlX} ${sourceY}, ${ctrlX} ${targetY}, ${targetX} ${targetY}`;
	// The cubic's midpoint (t = 0.5): its leftmost point when both ends share a column.
	const labelX = 0.125 * sourceX + 0.75 * ctrlX + 0.125 * targetX;
	const labelY = (sourceY + targetY) / 2;
	return { path, labelX, labelY, minX: Math.min(labelX, sourceX, targetX) };
}

/** The field(s) a data-flow line carries: `data` read as `sku` → "sku"; else the value's name. */
export function dataFlowFieldWords(df: Pick<DataFlowEdge, 'binding' | 'paths'>): string {
	const fields: string[] = [];
	for (const p of df.paths ?? []) {
		const last = p[p.length - 1];
		if (last && !fields.includes(last)) fields.push(last);
	}
	if (fields.length === 0) return df.binding;
	return fields.length > 2
		? `${fields.slice(0, 2).join(', ')} +${fields.length - 2}`
		: fields.join(', ');
}

export type Box = { left: number; top: number; right: number; bottom: number };

/**
 * How far to move a data-flow label down so it clears every branch pill ("Yes", "No") it would
 * sit on (SYN-975). Boxes are in one coordinate space; the answer is in that space too. Moving
 * down past one pill can land on the next, so it settles over all of them.
 */
export function clearOfPills(label: Box, pills: readonly Box[], gap = 4): number {
	let shift = 0;
	for (let pass = 0; pass < pills.length; pass++) {
		let moved = false;
		for (const p of pills) {
			const top = label.top + shift;
			const bottom = label.bottom + shift;
			const overlaps =
				label.left < p.right &&
				label.right > p.left &&
				top < p.bottom + gap &&
				bottom > p.top - gap;
			if (overlaps) {
				shift = p.bottom + gap - label.top;
				moved = true;
			}
		}
		if (!moved) break;
	}
	return shift;
}
