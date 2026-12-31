import { describe, expect, it } from 'vitest';
import { placePopover } from './popover-placement';

const VIEWPORT = { width: 1440, height: 900 };
const SIZE = { width: 384, height: 400 };

describe('placePopover', () => {
	it('sits to the right of the point and hangs down from just above it', () => {
		const p = placePopover({ x: 720, y: 320 }, SIZE, VIEWPORT);
		expect(p).toEqual({ left: 732, top: 304, side: 'right', vertical: 'below' });
	});

	it('flips to the left when the right edge is too close', () => {
		const p = placePopover({ x: 1300, y: 200 }, SIZE, VIEWPORT);
		expect(p.side).toBe('left');
		expect(p.left).toBe(1300 - 12 - 384);
		expect(p.left + SIZE.width).toBeLessThanOrEqual(VIEWPORT.width - 8);
	});

	it('flips above when the bottom edge is too close', () => {
		const p = placePopover({ x: 300, y: 800 }, SIZE, VIEWPORT);
		expect(p.vertical).toBe('above');
		expect(p.top).toBe(800 + 16 - 400);
		expect(p.top + SIZE.height).toBeLessThanOrEqual(VIEWPORT.height - 8);
	});

	it('flips both ways in the bottom-right corner', () => {
		const p = placePopover({ x: 1430, y: 890 }, SIZE, VIEWPORT);
		expect(p.side).toBe('left');
		expect(p.vertical).toBe('above');
	});

	it('is clamped inside a viewport too small for either side', () => {
		const small = { width: 420, height: 450 };
		const p = placePopover({ x: 200, y: 220 }, SIZE, small);
		expect(p.left).toBeGreaterThanOrEqual(8);
		expect(p.left + SIZE.width).toBeLessThanOrEqual(small.width - 8);
		expect(p.top).toBeGreaterThanOrEqual(8);
		expect(p.top + SIZE.height).toBeLessThanOrEqual(small.height - 8);
		expect(p.vertical).toBe('clamped');
	});

	it('never starts above the top margin near the top edge', () => {
		const p = placePopover({ x: 100, y: 4 }, SIZE, VIEWPORT);
		expect(p.top).toBe(8);
		expect(p.vertical).toBe('below');
	});

	it('centres near the top when there is no point', () => {
		const p = placePopover(null, SIZE, VIEWPORT);
		expect(p.side).toBe('center');
		expect(p.left).toBe((1440 - 384) / 2);
		expect(p.top).toBe(96);
	});

	it('honours gap and lead for a menu at the cursor', () => {
		const p = placePopover({ x: 100, y: 100 }, { width: 224, height: 300 }, VIEWPORT, {
			gap: 2,
			lead: 0
		});
		expect(p).toMatchObject({ left: 102, top: 100 });
	});
});
