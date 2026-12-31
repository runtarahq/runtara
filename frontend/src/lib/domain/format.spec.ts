import { afterEach, describe, expect, it, vi } from 'vitest';
import { ago, clock, clockSeconds, duration, monogram, num, plural } from './format';

describe('format helpers', () => {
	afterEach(() => {
		vi.useRealTimers();
	});

	it('formats numbers and plurals with en-US grouping', () => {
		expect(num(0)).toBe('0');
		expect(num(1234)).toBe('1,234');
		expect(num(1_500_000)).toBe('1,500,000');

		expect(plural(0, 'run')).toBe('0 runs');
		expect(plural(1, 'run')).toBe('1 run');
		expect(plural(1200, 'run')).toBe('1,200 runs');
		expect(plural(2, 'entry', 'entries')).toBe('2 entries');
		expect(plural(1, 'entry', 'entries')).toBe('1 entry');
	});

	it('formats clock and clockSeconds deterministically for explicit timeZones', () => {
		const iso = '2026-06-15T14:05:09Z';
		expect(clock(iso, 'UTC')).toBe('14:05');
		expect(clock(iso, 'Europe/Berlin')).toBe('16:05');

		expect(clockSeconds(iso, 'UTC')).toBe('14:05:09');
		expect(clockSeconds(iso, 'America/New_York')).toBe('10:05:09');
	});

	it('formats relative ago strings across seconds, minutes, hours, days, and future timestamps', () => {
		const now = Date.parse('2026-06-15T12:00:00Z');
		const at = (deltaMs: number) => new Date(now - deltaMs).toISOString();

		expect(ago(at(-10_000), now)).toBe('just now');
		expect(ago(at(0), now)).toBe('just now');
		expect(ago(at(44_000), now)).toBe('just now');
		expect(ago(at(45_000), now)).toBe('1 min ago');
		expect(ago(at(4 * 60_000), now)).toBe('4 min ago');
		expect(ago(at(59 * 60_000), now)).toBe('59 min ago');
		expect(ago(at(60 * 60_000), now)).toBe('1 h ago');
		expect(ago(at(23 * 3600_000), now)).toBe('23 h ago');
		expect(ago(at(24 * 3600_000), now)).toBe('1 day ago');
		expect(ago(at(72 * 3600_000), now)).toBe('3 days ago');

		vi.useFakeTimers();
		vi.setSystemTime(now);
		expect(ago(at(120_000))).toBe('2 min ago');
	});

	it('formats durations across null, ms, seconds, and minutes', () => {
		expect(duration(null)).toBe('—');
		expect(duration(0)).toBe('0 ms');
		expect(duration(820.4)).toBe('820 ms');
		expect(duration(1000)).toBe('1.0 s');
		expect(duration(2400)).toBe('2.4 s');
		expect(duration(9940)).toBe('9.9 s');
		expect(duration(10_000)).toBe('10 s');
		expect(duration(59_400)).toBe('59 s');
		expect(duration(59_500)).toBe('1 min');
		expect(duration(59_600)).toBe('1 min');
		expect(duration(60_000)).toBe('1 min');
		expect(duration(72_000)).toBe('1 min 12 s');
		expect(duration(119_400)).toBe('1 min 59 s');
		expect(duration(119_600)).toBe('2 min');
	});

	it('builds monograms for multi-word and single-word names', () => {
		expect(monogram('Paid Search')).toBe('PS');
		expect(monogram('Sales & Ops')).toBe('SO');
		expect(monogram('North-America')).toBe('NA');
		expect(monogram('Finance')).toBe('Fi');
		expect(monogram('x')).toBe('X');
		expect(monogram('')).toBe('');
	});
});
