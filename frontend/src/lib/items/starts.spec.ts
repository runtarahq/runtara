import { describe, expect, it } from 'vitest';
import type { InvocationTrigger } from '#lib/api/types.js';
import {
	answersWithResult,
	cronOf,
	nextRuns,
	presetOf,
	runLabelTemplate,
	runWords,
	startKind,
	startTitle,
	validCron
} from './starts.js';

const trig = (over: Partial<InvocationTrigger>): InvocationTrigger => ({
	id: 't1',
	active: true,
	trigger_type: 'HTTP',
	single_instance: false,
	created_at: '2026-12-01T00:00:00Z',
	updated_at: '2026-12-01T00:00:00Z',
	...over
});

describe('starts', () => {
	it('names a start by what people called it, else by what it is', () => {
		expect(startTitle(trig({ name: ' Orders ' }), 'UTC')).toBe('Orders');
		expect(startTitle(trig({}), 'UTC')).toBe('A request');
		expect(
			startTitle(trig({ trigger_type: 'CRON', configuration: { expression: '0 6 * * *' } }), 'UTC')
		).toBe('Every day at 06:00');
		expect(startTitle(trig({ trigger_type: 'APPLICATION', app: 'Stripe' }), 'UTC')).toBe(
			'An event from Stripe'
		);
		expect(startKind(trig({ trigger_type: 'EMAIL' }))).toBe('email');
	});

	it('reads whether a request is answered with the run’s result', () => {
		expect(answersWithResult(trig({ configuration: { synchronous: true } }))).toBe(true);
		expect(answersWithResult(trig({ configuration: {} }))).toBe(false);
		expect(
			runLabelTemplate(trig({ configuration: { run_label_template: 'po-{field:/id}' } }))
		).toBe('po-{field:/id}');
		expect(runLabelTemplate(trig({ configuration: {} }))).toBe('');
	});

	it('round-trips presets and cron', () => {
		for (const [cron, preset] of [
			['15 * * * *', 'hourly'],
			['0 6 * * *', 'daily'],
			['30 8 * * 1-5', 'weekdays'],
			['0 9 * * 1', 'weekly']
		] as const) {
			const p = presetOf(cron);
			expect(p.preset).toBe(preset);
			expect(cronOf(p)).toBe(cron);
		}
		expect(presetOf('*/5 * * * *').preset).toBe('custom');
		expect(cronOf({ preset: 'custom', time: '06:00', weekday: 1 })).toBeNull();
	});

	it('tells a readable cron from one it cannot read', () => {
		expect(validCron('0 6 * * *')).toBe(true);
		expect(validCron('*/15 9-17 * * MON-FRI')).toBe(true);
		expect(validCron('0 0 6 * * *')).toBe(true);
		expect(validCron('*/15 * * * * *')).toBe(true);
		expect(validCron('0 9 * * 0,6')).toBe(true);
		expect(validCron('0 9 * * 6,0')).toBe(true);
		expect(validCron('0 9 * * SAT,SUN')).toBe(true);
		expect(validCron('0 9 * * SAT-SUN')).toBe(true);
		expect(validCron('0 9 * * 7')).toBe(true);
		expect(validCron('0 0 9 * * 7')).toBe(true);
		expect(validCron('0 6 * *')).toBe(false);
		expect(validCron('61 6 * * *')).toBe(false);
		expect(validCron('61 0 6 * * *')).toBe(false);
		expect(validCron('a b c d e')).toBe(false);
		expect(validCron('0 0 6 * * * *')).toBe(false);
	});

	it('normalizes Sunday 7 and supports 6-part zero-second expressions in presetOf', () => {
		expect(presetOf('0 9 * * 7')).toEqual({ preset: 'weekly', time: '09:00', weekday: 0 });
		expect(presetOf('0 0 6 * * *')).toEqual({ preset: 'daily', time: '06:00', weekday: 1 });
		expect(presetOf('0 15 * * * *')).toEqual({ preset: 'hourly', time: '00:15', weekday: 1 });
		expect(presetOf('0 30 8 * * 1-5')).toEqual({ preset: 'weekdays', time: '08:30', weekday: 1 });
		expect(presetOf('0 0 9 * * 7')).toEqual({ preset: 'weekly', time: '09:00', weekday: 0 });
		expect(presetOf('30 0 6 * * *').preset).toBe('custom');
		expect(presetOf('0 9 * * 0,6').preset).toBe('custom');
	});

	it('works out the next runs in the schedule’s own zone', () => {
		const from = Date.parse('2026-12-02T10:00:00Z'); // a Wednesday
		const daily = nextRuns('0 6 * * *', 'UTC', 3, from).map((d) => d.toISOString());
		expect(daily).toEqual([
			'2026-12-03T06:00:00.000Z',
			'2026-12-04T06:00:00.000Z',
			'2026-12-05T06:00:00.000Z'
		]);
		// 6-part cron computes seconds accurately.
		expect(nextRuns('30 15 10 * * *', 'UTC', 2, from).map((d) => d.toISOString())).toEqual([
			'2026-12-02T10:15:30.000Z',
			'2026-12-03T10:15:30.000Z'
		]);
		// Sunday 7 and weekend expressions work in nextRuns.
		expect(nextRuns('0 9 * * 7', 'UTC', 1, from)[0].toISOString()).toBe('2026-12-06T09:00:00.000Z');
		expect(
			nextRuns('0 9 * * 0,6', 'UTC', 2, from).map((d) => d.toISOString().slice(0, 10))
		).toEqual(['2026-12-05', '2026-12-06']);
		expect(
			nextRuns('0 9 * * SAT,SUN', 'UTC', 2, from).map((d) => d.toISOString().slice(0, 10))
		).toEqual(['2026-12-05', '2026-12-06']);
		// 06:00 in Berlin is 05:00 UTC in winter.
		expect(nextRuns('0 6 * * *', 'Europe/Berlin', 1, from)[0].toISOString()).toBe(
			'2026-12-03T05:00:00.000Z'
		);
		// Weekdays skip the weekend: Thu, Fri, then Mon.
		expect(
			nextRuns('0 6 * * 1-5', 'UTC', 3, from).map((d) => d.toISOString().slice(0, 10))
		).toEqual(['2026-12-03', '2026-12-04', '2026-12-07']);
		// Hourly fires later the same day.
		expect(nextRuns('30 * * * *', 'UTC', 1, from)[0].toISOString()).toBe(
			'2026-12-02T10:30:00.000Z'
		);
		expect(nextRuns('nonsense', 'UTC', 3, from)).toEqual([]);
		expect(runWords(new Date('2026-12-03T05:00:00Z'), 'Europe/Berlin')).toBe('Thu 3 Dec · 06:00');
	});
});
