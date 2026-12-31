import { describe, expect, it } from 'vitest';
import { DEFAULT_FIT, fitViewport, graphExtent } from './viewport';
import type { StudioFlowNode } from '../layout';

describe('fitViewport', () => {
	it('opens a small graph at 100%, its top under the padding, its main line in the middle', () => {
		const vp = fitViewport({ x: 0, y: 0, width: 280, height: 400 }, 1200, 800, 140);
		expect(vp.zoom).toBe(1);
		expect(vp.y).toBe(DEFAULT_FIT.padding);
		// Screen x of the main line = canvas centre.
		expect(vp.x + 140 * vp.zoom).toBe(600);
	});

	it('zooms out to fit, but never below a readable 0.8', () => {
		const fits = fitViewport({ x: 0, y: 0, width: 600, height: 1000 }, 1200, 1000, 300);
		expect(fits.zoom).toBeCloseTo((1000 - 96) / 1000, 5);
		expect(fits.zoom).toBeGreaterThanOrEqual(0.8);

		const tall = fitViewport({ x: 0, y: 0, width: 900, height: 4000 }, 1200, 800, 300);
		expect(tall.zoom).toBe(0.8);
		// Shows the top, centred on the main line rather than the bounding box.
		expect(tall.y).toBe(DEFAULT_FIT.padding);
		expect(tall.x + 300 * tall.zoom).toBe(600);
	});

	it('nudges the main line off centre only as far as needed to keep a graph that fits in view', () => {
		// Main line near the left of a wide graph (notes and a side path on the right).
		const bounds = { x: 0, y: 0, width: 1000, height: 300 };
		const vp = fitViewport(bounds, 1200, 800, 140);
		expect(vp.zoom).toBe(1);
		expect(vp.x + bounds.x * vp.zoom).toBeGreaterThanOrEqual(DEFAULT_FIT.padding - 1e-9);
		expect(vp.x + (bounds.x + bounds.width) * vp.zoom).toBeLessThanOrEqual(
			1200 - DEFAULT_FIT.padding + 1e-9
		);
	});

	it('keeps a graph wider than the canvas centred on its main line', () => {
		const vp = fitViewport({ x: -500, y: 20, width: 3000, height: 400 }, 1000, 800, 140);
		expect(vp.zoom).toBe(0.8);
		expect(vp.x + 140 * 0.8).toBe(500);
		expect(vp.y + 20 * 0.8).toBe(DEFAULT_FIT.padding);
	});

	it('returns the identity viewport before the canvas or graph has a size', () => {
		expect(fitViewport({ x: 0, y: 0, width: 0, height: 0 }, 800, 600)).toEqual({
			x: 0,
			y: 0,
			zoom: 1
		});
		expect(fitViewport({ x: 0, y: 0, width: 10, height: 10 }, 0, 0)).toEqual({
			x: 0,
			y: 0,
			zoom: 1
		});
	});
});

describe('graphExtent', () => {
	it('spans every node (children relative to parents) and puts the main line at Starts', () => {
		const node = (
			id: string,
			x: number,
			y: number,
			width: number,
			height: number,
			extra: Partial<StudioFlowNode> = {}
		): StudioFlowNode =>
			({ id, position: { x, y }, width, height, data: {}, ...extra }) as StudioFlowNode;
		const nodes = [
			node('start', 100, 0, 280, 42, {
				data: { flowNode: { id: 'start', kind: 'Start' } as never }
			}),
			node('box', 0, 100, 500, 300),
			node('inner', 400, 250, 280, 76, { parentId: 'box' })
		];
		const { bounds, spineX } = graphExtent(nodes);
		expect(bounds).toEqual({ x: 0, y: 0, width: 680, height: 426 });
		expect(spineX).toBe(240);
		expect(graphExtent([]).bounds).toBeNull();
	});
});
