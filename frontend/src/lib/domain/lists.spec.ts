import { describe, expect, it } from 'vitest';
import type { Rollup, RunSummary, SpaceRow } from '#lib/api/types.js';
import { applyRun, matchesRunFilter, noMatches, runHref } from './activity';
import { capSection, compareRecent } from './sections';
import { filterSpaces, handsWorkTo, sortSpaces } from './spaces';
import { runStatusLabel, spaceStatus, workflowStatus } from './status';

const rollup = (p: Partial<Rollup>): Rollup => ({
	scope: { spaceId: 'x' },
	runsToday: 0,
	failing: 0,
	waiting: 0,
	running: 0,
	handoffsToday: 0,
	workflows: 1,
	connections: 0,
	spaces: 0,
	series24h: [],
	handsWorkTo: [],
	status: { tone: 'ok', text: '' },
	...p
});
const row = (name: string, p: Partial<Rollup>): SpaceRow => ({
	space: {
		id: name,
		name,
		slug: name,
		parentId: 'top',
		dimensionId: 'd',
		path: [],
		icon: null,
		createdAt: ''
	},
	subSpaceNames: [],
	rollup: rollup(p)
});

describe('spaces on an overview', () => {
	const rows = [
		row('Quiet', { runsToday: 5 }),
		row('Busy', { runsToday: 500 }),
		row('Waits', { waiting: 2, runsToday: 1 }),
		row('Breaks', { failing: 1, runsToday: 3 }),
		row('Both', { failing: 1, waiting: 1, runsToday: 2 })
	];
	it('sorts by attention: failing, then waiting, then busiest', () => {
		expect(sortSpaces(rows, 'attention').map((r) => r.space.name)).toEqual([
			'Both',
			'Breaks',
			'Waits',
			'Busy',
			'Quiet'
		]);
	});
	it('sorts by runs and A–Z', () => {
		expect(sortSpaces(rows, 'runs').map((r) => r.space.name)[0]).toBe('Busy');
		expect(sortSpaces(rows, 'name').map((r) => r.space.name)).toEqual([
			'Both',
			'Breaks',
			'Busy',
			'Quiet',
			'Waits'
		]);
	});
	it('filters to those that need attention', () => {
		expect(
			filterSpaces(rows, 'attention')
				.map((r) => r.space.name)
				.sort()
		).toEqual(['Both', 'Breaks', 'Waits']);
		expect(filterSpaces(rows, 'all')).toHaveLength(5);
	});
	it('names hand-offs after the called workflow, first + N', () => {
		const h = (n: string, c: number) => ({
			toSpaceId: n,
			toSpaceName: n,
			workflowId: n,
			workflowName: 'Create invoice',
			countToday: c
		});
		expect(handsWorkTo(rollup({ handsWorkTo: [h('Finance', 49)] }))).toBe(
			'Finance · Create invoice · 49'
		);
		expect(handsWorkTo(rollup({ handsWorkTo: [h('Finance', 49), h('Ops', 3), h('IT', 1)] }))).toBe(
			'Finance · Create invoice · 49 + 2'
		);
		expect(handsWorkTo(rollup({}))).toBeNull();
	});
});

describe('overview sections (at most five, problems always shown)', () => {
	type T = { id: string; bad: boolean; at: string | null };
	const items: T[] = Array.from({ length: 8 }, (_, i) => ({
		id: `t${i}`,
		bad: i === 7,
		at: `2026-11-26T0${i}:00:00Z`
	}));
	it('shows the five most recently active', () => {
		const c = capSection(
			items.map((x) => ({ ...x, bad: false })),
			{ isProblem: (t) => t.bad, activeAt: (t) => t.at }
		);
		expect(c.shown.map((t) => t.id)).toEqual(['t7', 't6', 't5', 't4', 't3']);
		expect(c).toMatchObject({ total: 8, hasMore: true });
	});
	it('puts problems first, inside the cap when there is room', () => {
		const old = items.map((x, i) => ({ ...x, bad: i === 0 }));
		const c = capSection(old, { isProblem: (t) => t.bad, activeAt: (t) => t.at });
		expect(c.shown.map((t) => t.id)).toEqual(['t0', 't7', 't6', 't5', 't4']);
	});
	it('shows every problem even above the cap', () => {
		const many = items.map((x, i) => ({ ...x, bad: i < 6 }));
		expect(capSection(many, { isProblem: (t) => t.bad, activeAt: (t) => t.at }).shown).toHaveLength(
			6
		);
	});
	it('puts never-active things last', () => {
		expect([null, '2026-01-01', '2026-02-01'].sort(compareRecent)).toEqual([
			'2026-02-01',
			'2026-01-01',
			null
		]);
	});
});

describe('Activity', () => {
	const run = (status: RunSummary['status'], id = 'r1'): RunSummary => ({
		id,
		workflowId: 'w',
		workflowName: 'W',
		spaceId: 's',
		spacePath: 'S',
		startedBy: 'Every hour',
		startedAt: '',
		durationMs: null,
		status,
		statusText: '',
		decisionId: status === 'suspended' ? 'd1' : null,
		runLabel: null
	});
	it('filters as the person reads them', () => {
		expect(matchesRunFilter('retrying', 'running')).toBe(true);
		expect(matchesRunFilter('paused', 'suspended')).toBe(true);
		expect(matchesRunFilter('paused', 'running')).toBe(false);
		expect(matchesRunFilter('sample', 'completed')).toBe(true);
		expect(matchesRunFilter('cancelled', 'completed')).toBe(false);
		expect(matchesRunFilter('failed', 'all')).toBe(true);
	});
	it('a waiting row opens the decision; others open their run', () => {
		expect(runHref(run('suspended'))).toBe('/waiting?d=d1');
		expect(runHref(run('failed'))).toBe('/runs/r1');
	});
	it('adds new runs on top, changes known ones in place, and inserts newly matching changed runs', () => {
		const list = [run('completed', 'a')];
		expect(applyRun(list, run('running', 'b'), 'all', true).map((r) => r.id)).toEqual(['b', 'a']);
		expect(applyRun(list, run('failed', 'a'), 'all', false)[0].status).toBe('failed');
		// Under "Failed", a run that stops failing leaves; a changed run that newly fails enters newest-first.
		expect(applyRun([run('failed', 'a')], run('completed', 'a'), 'failed', false)).toEqual([]);
		expect(applyRun([], run('failed', 'c'), 'failed', false)).toEqual([run('failed', 'c')]);
		const older = { ...run('failed', 'old'), startedAt: '2026-11-26T08:00:00Z' };
		const newer = { ...run('failed', 'new'), startedAt: '2026-11-26T10:00:00Z' };
		const mid = { ...run('failed', 'mid'), startedAt: '2026-11-26T09:00:00Z' };
		expect(applyRun([newer, older], mid, 'failed', false).map((r) => r.id)).toEqual([
			'new',
			'mid',
			'old'
		]);
	});
	it('says when nothing matches', () => {
		expect(noMatches('today')).toBe('No runs like that today.');
	});
});

describe('status words', () => {
	it('for a space', () => {
		expect(spaceStatus(1, 1, 3)).toEqual({ tone: 'failed', text: '1 failing · 1 waiting' });
		expect(spaceStatus(0, 2, 3)).toEqual({ tone: 'waiting', text: '2 waiting' });
		expect(spaceStatus(0, 0, 3)).toEqual({ tone: 'ok', text: 'All healthy' });
		expect(spaceStatus(0, 0, 0)).toEqual({ tone: 'muted', text: 'Nothing here yet' });
	});
	it('for a workflow, the first that applies', () => {
		const base = {
			failing: false,
			waiting: false,
			stepCount: 3,
			needsConnection: null,
			realRuns: 4,
			samplesReceived: 0
		};
		expect(workflowStatus({ ...base, failing: true, waiting: true }).text).toBe('Failing');
		expect(workflowStatus({ ...base, waiting: true }).text).toBe('Waiting on a person');
		expect(
			workflowStatus({ ...base, stepCount: 0, realRuns: 0, needsConnection: 'Stripe' }).text
		).toBe('No steps yet');
		// A workflow that has run is not "No steps yet", whatever its runtime steps.
		expect(workflowStatus({ ...base, stepCount: 0 }).text).toBe('Healthy');
		expect(workflowStatus({ ...base, needsConnection: 'Stripe' }).text).toBe(
			'Needs Stripe connected'
		);
		expect(workflowStatus({ ...base, realRuns: 0, samplesReceived: 1 }).text).toBe(
			'Listening · 1 sample received'
		);
		expect(workflowStatus({ ...base, realRuns: 0 }).text).toBe('Listening');
		expect(workflowStatus({ ...base, realRuns: 0, hasStart: false }).text).toBe('Not run yet');
		expect(workflowStatus(base)).toEqual({ tone: 'ok', text: 'Healthy' });
	});
	it('for a run', () => {
		expect(runStatusLabel('sample').text).toBe('Sample received');
		expect(runStatusLabel('cancelled')).toEqual({ tone: 'muted', text: 'Stopped' });
	});
});
