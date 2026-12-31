import { describe, expect, it } from 'vitest';
import type { RunSummary } from '#lib/api/types.js';
import { customRange, matchesQuery, noMatches } from './activity';
import {
	endReason,
	errorEnvelope,
	runActions,
	statusHead,
	statusWords,
	stepTitle,
	stopReason,
	waitReason
} from './run';

describe('run controls by state (10)', () => {
	const at = (
		status: RunSummary['status'],
		extra: { failedStep?: number | null; decisionId?: string | null } = {}
	) =>
		runActions({
			status,
			failedStep: extra.failedStep ?? null,
			decisionId: extra.decisionId ?? null
		});
	it('a running run can be paused or stopped', () => {
		expect(at('running')).toMatchObject({
			pause: true,
			stop: true,
			resume: false,
			runAgain: false,
			retry: false
		});
	});
	it('a paused run can be resumed or stopped', () => {
		expect(at('paused')).toMatchObject({ resume: true, stop: true, pause: false });
	});
	it('a waiting run points to its question', () => {
		expect(at('suspended', { decisionId: 'd1' })).toMatchObject({
			answer: true,
			pause: true,
			stop: true
		});
	});
	it('a failed run retries from its step or runs again', () => {
		expect(at('failed', { failedStep: 3 })).toMatchObject({
			retry: true,
			runAgain: true,
			stop: false
		});
	});
	it('a finished run runs again or opens its workflow; a stopped one only runs again', () => {
		expect(at('completed')).toMatchObject({ runAgain: true, openWorkflow: true, pause: false });
		expect(at('cancelled')).toMatchObject({ runAgain: true, openWorkflow: false, resume: false });
	});
	it('says why a run ended or what it waits for, in words', () => {
		expect(endReason('user_initiated')).toBe('Stopped by a person');
		expect(endReason('queue_timeout')).toBe('Gave up waiting to start');
		expect(endReason(null)).toBeNull();
		expect(endReason('normal_completion', 'completed')).toBe('Finished');
		expect(endReason('normal_completion', 'failed')).toBeNull();
		expect(waitReason('waiting_instances')).toBe('Waiting for the runs it started');
		expect(waitReason('paused')).toBe('Paused by a person');
	});
});

describe('Activity filters (09)', () => {
	const run: RunSummary = {
		id: 'run_8f2c41',
		workflowId: 'wf_reorder',
		workflowName: 'Re-order stock below threshold',
		spaceId: 's',
		spacePath: 'Operations › Inventory',
		startedBy: 'Every hour',
		startedAt: '2026-11-26T09:00:00Z',
		durationMs: 1,
		status: 'failed',
		statusText: 'Failed at step 3',
		decisionId: null,
		runLabel: 'hourly reorder'
	};
	it('match search on label, workflow name or run id', () => {
		expect(matchesQuery(run, { search: 'HOURLY' })).toBe(true);
		expect(matchesQuery(run, { search: 're-order' })).toBe(true);
		expect(matchesQuery(run, { search: '8f2c' })).toBe(true);
		expect(matchesQuery(run, { search: 'payroll' })).toBe(false);
	});
	it('match workflow, exact label, status and dates together', () => {
		expect(
			matchesQuery(run, { workflowId: 'wf_reorder', runLabel: 'hourly reorder', show: 'failed' })
		).toBe(true);
		expect(matchesQuery(run, { runLabel: 'hourly' })).toBe(false);
		expect(matchesQuery(run, { show: 'completed' })).toBe(false);
		expect(matchesQuery(run, { createdFrom: '2026-11-26T10:00:00Z' })).toBe(false);
	});
	it('turns two dates into a range that includes the whole last day', () => {
		const r = customRange('2026-11-01', '2026-11-02');
		expect(Date.parse(r.createdTo!) - Date.parse(r.createdFrom!)).toBe(2 * 86_400_000);
		expect(customRange('', '')).toEqual({ createdFrom: undefined, createdTo: undefined });
		expect(noMatches('custom')).toBe('No runs like that in these dates.');
	});
	it('computes customRange in the workspace time zone, including across DST transitions', () => {
		// Europe/Berlin in November is CET (UTC+1): 2026-11-01 00:00 CET = 2026-10-31T23:00:00.000Z
		const nov = customRange('2026-11-01', '2026-11-02', 'Europe/Berlin');
		expect(nov.createdFrom).toBe('2026-10-31T23:00:00.000Z');
		expect(nov.createdTo).toBe('2026-11-02T23:00:00.000Z');
		// Spring forward in Europe/Berlin (2026-03-29): 23-hour day (UTC+1 -> UTC+2)
		const spring = customRange('2026-03-29', '2026-03-29', 'Europe/Berlin');
		expect(spring.createdFrom).toBe('2026-03-28T23:00:00.000Z');
		expect(spring.createdTo).toBe('2026-03-29T22:00:00.000Z');
		expect(Date.parse(spring.createdTo!) - Date.parse(spring.createdFrom!)).toBe(23 * 3_600_000);
		// Fall back in Europe/Berlin (2026-10-25): 25-hour day (UTC+2 -> UTC+1)
		const fall = customRange('2026-10-25', '2026-10-25', 'Europe/Berlin');
		expect(fall.createdFrom).toBe('2026-10-24T22:00:00.000Z');
		expect(fall.createdTo).toBe('2026-10-25T23:00:00.000Z');
		expect(Date.parse(fall.createdTo!) - Date.parse(fall.createdFrom!)).toBe(25 * 3_600_000);
	});
	it('handles midnight-transition DST zones like America/Havana and normal/invalid zones', () => {
		// America/Havana springs forward at midnight (00:00 -> 01:00) on 2026-03-08: 23h day starting at 01:00 local
		const havanaSpring = customRange('2026-03-08', '2026-03-08', 'America/Havana');
		expect(havanaSpring).toEqual({
			createdFrom: '2026-03-08T05:00:00.000Z',
			createdTo: '2026-03-09T04:00:00.000Z'
		});
		expect(Date.parse(havanaSpring.createdTo!) - Date.parse(havanaSpring.createdFrom!)).toBe(
			23 * 3_600_000
		);
		// Fall-back in America/Havana (2026-11-01, 01:00 -> 00:00): 25h day
		const havanaFall = customRange('2026-11-01', '2026-11-01', 'America/Havana');
		expect(havanaFall).toEqual({
			createdFrom: '2026-11-01T04:00:00.000Z',
			createdTo: '2026-11-02T05:00:00.000Z'
		});
		expect(Date.parse(havanaFall.createdTo!) - Date.parse(havanaFall.createdFrom!)).toBe(
			25 * 3_600_000
		);
		// America/New_York spring forward (02:00 -> 03:00) & UTC & invalid timezone fallback
		expect(customRange('2026-03-08', '2026-03-08', 'America/New_York')).toEqual({
			createdFrom: '2026-03-08T05:00:00.000Z',
			createdTo: '2026-03-09T04:00:00.000Z'
		});
		expect(customRange('2026-03-08', '2026-03-08', 'UTC')).toEqual({
			createdFrom: '2026-03-08T00:00:00.000Z',
			createdTo: '2026-03-09T00:00:00.000Z'
		});
		const fallback = customRange('2026-03-08', '2026-03-08', 'Not/A_Zone');
		expect(fallback.createdFrom).toBeDefined();
		expect(fallback.createdTo).toBeDefined();
	});
});

describe('why a run stopped (10)', () => {
	it("words the run's own error, and leaves others as written", () => {
		expect(stopReason("the run outlived its workflow's :max-lifetime and was stopped")).toBe(
			'It ran longer than its workflow lets a run live, so it was stopped'
		);
		expect(stopReason('guest memory limit exceeded')).toBe('It ran out of memory');
		expect(stopReason('host lost the lease')).toBe('Host lost the lease');
		expect(stopReason(null)).toBeNull();
		const env =
			'{"category":"permanent","code":"TOO_MANY_UNMATCHED","context":{},"message":"3 payments could not be matched","stepId":"error-2","stepName":"Unnamed"}';
		expect(stopReason(env)).toBe('3 payments could not be matched (TOO_MANY_UNMATCHED)');
		expect(statusHead(`Failed at step 2: ${env}`)).toBe('Failed at step 2');
		expect(statusWords(`Failed at step 2: ${env}`)).toBe(
			'Failed at step 2: 3 payments could not be matched (TOO_MANY_UNMATCHED)'
		);
		expect(statusWords('Failed at step 2')).toBe('Failed at step 2');
		expect(errorEnvelope('not json {oops')).toBeNull();
		expect(errorEnvelope(env)?.stepId).toBe('error-2');
		expect(
			stepTitle({ stepId: 'cond-1', stepName: 'cond-1', kindLabel: 'Conditional', named: false })
		).toBe('Conditional');
		expect(
			stepTitle({ stepId: 'answer', stepName: 'Approve', kindLabel: 'Wait', named: true })
		).toBe('Approve');
		expect(stopReason('  ')).toBeNull();
	});
});
