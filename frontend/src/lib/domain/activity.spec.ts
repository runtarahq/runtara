import { describe, expect, it, vi } from 'vitest';
import type { LabelledRun } from '#lib/run/run-label.js';
import { applyRun, matchesQuery, matchesRunShow, rangeBounds } from './activity';

function makeRun(over: Partial<LabelledRun> = {}): LabelledRun {
	return {
		id: 'run_1',
		workflowId: 'wf_1',
		workflowName: 'Order lifecycle',
		spaceId: 'sp_top',
		spacePath: 'Acme',
		startedBy: 'manual',
		startedAt: '2026-12-19T10:00:00Z',
		durationMs: 100,
		status: 'failed',
		statusText: 'Failed at step 2: timeout',
		decisionId: null,
		runLabel: 'ORD-1',
		...over
	};
}

describe('activity live filtering for turned_away and failed', () => {
	const turnedAwayByTermination = makeRun({
		id: 'run_away_1',
		terminationType: 'label_refused',
		statusText: 'Failed'
	});
	const turnedAwayByText = makeRun({
		id: 'run_away_2',
		statusText: "The run never started: run label 'ORD-1' is held by run run_holder"
	});
	const realFailure = makeRun({
		id: 'run_fail_1',
		status: 'failed',
		statusText: 'Failed at step 2: timeout'
	});

	it('matchesRunShow keeps only turned-away runs for turned_away and excludes them from failed', () => {
		expect(matchesRunShow(turnedAwayByTermination, 'turned_away')).toBe(true);
		expect(matchesRunShow(turnedAwayByText, 'turned_away')).toBe(true);
		expect(matchesRunShow(realFailure, 'turned_away')).toBe(false);

		expect(matchesRunShow(turnedAwayByTermination, 'failed')).toBe(false);
		expect(matchesRunShow(turnedAwayByText, 'failed')).toBe(false);
		expect(matchesRunShow(realFailure, 'failed')).toBe(true);
		expect(matchesRunShow(turnedAwayByTermination, 'all')).toBe(true);
	});

	it('matchesQuery filters live SSE events properly for turned_away and failed', () => {
		expect(matchesQuery(turnedAwayByTermination, { show: 'turned_away' })).toBe(true);
		expect(matchesQuery(realFailure, { show: 'turned_away' })).toBe(false);
		expect(matchesQuery(turnedAwayByTermination, { show: 'failed' })).toBe(false);
		expect(matchesQuery(realFailure, { show: 'failed' })).toBe(true);
	});

	it('applyRun inserts turned-away runs only under turned_away/all and removes transitioned runs', () => {
		expect(applyRun([], turnedAwayByTermination, 'turned_away', true).map((r) => r.id)).toEqual([
			'run_away_1'
		]);
		expect(applyRun([], realFailure, 'turned_away', true)).toEqual([]);
		expect(applyRun([], turnedAwayByTermination, 'failed', true)).toEqual([]);
		expect(applyRun([], realFailure, 'failed', true).map((r) => r.id)).toEqual(['run_fail_1']);

		// A run that becomes label_refused is dropped from the failed list.
		expect(
			applyRun([realFailure], { ...realFailure, terminationType: 'label_refused' }, 'failed', false)
		).toEqual([]);
	});
});

describe('rangeBounds', () => {
	it('computes UTC bounds for today, yesterday, 7d, and custom', () => {
		vi.useFakeTimers();
		vi.setSystemTime(new Date('2026-12-20T15:30:00Z'));
		try {
			expect(rangeBounds('today', '', '', 'UTC')).toEqual({
				createdFrom: '2026-12-20T00:00:00.000Z'
			});
			expect(rangeBounds('yesterday', '', '', 'UTC')).toEqual({
				createdFrom: '2026-12-19T00:00:00.000Z',
				createdTo: '2026-12-20T00:00:00.000Z'
			});
			expect(rangeBounds('7d', '', '', 'UTC')).toEqual({
				createdFrom: '2026-12-14T00:00:00.000Z'
			});
			expect(rangeBounds('custom', '2026-12-01', '2026-12-03', 'UTC')).toEqual({
				createdFrom: '2026-12-01T00:00:00.000Z',
				createdTo: '2026-12-04T00:00:00.000Z'
			});
		} finally {
			vi.useRealTimers();
		}
	});
});
