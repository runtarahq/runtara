import { describe, expect, it } from 'vitest';
import { parseIcon, SUGGESTED_ICONS } from './icon';

describe('space icons (06)', () => {
	it('take one emoji, including flags, skin tones and joined emoji', () => {
		for (const e of ['📦', '🇺🇦', '👍🏽', '👩‍💻', '❤️', '🛠️'])
			expect(parseIcon(e)).toEqual({ ok: true, icon: e });
		expect(parseIcon('  🚀 ')).toEqual({ ok: true, icon: '🚀' });
	});
	it('treat empty as no icon', () => {
		expect(parseIcon('')).toEqual({ ok: true, icon: null });
	});
	it('refuse letters, digits and more than one emoji', () => {
		for (const s of ['A', 'Ops', '1', '📦📦', 'a📦', '#']) expect(parseIcon(s).ok).toBe(false);
	});
	it('offer only icons that parse', () => {
		for (const e of SUGGESTED_ICONS) expect(parseIcon(e).ok).toBe(true);
	});
});
