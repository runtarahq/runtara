import { describe, expect, it } from 'vitest';
import {
	holderWords,
	isTurnedAway,
	isWaitingTurn,
	keepForShow,
	ordinal,
	recordHref,
	runPhrase,
	serverShow,
	shortRunName,
	starterColumn,
	starterWords,
	turnedAway,
	turnedAwayEnded,
	turnedAwayExplanation,
	turnedAwayReason,
	waitingExplanation,
	waitingLine,
	type LabelledRun
} from './run-label';

const TZ = 'UTC';
const NOW = Date.parse('2026-11-30T12:00:00Z');

function run(over: Partial<LabelledRun> = {}): LabelledRun {
	return {
		id: 'run_9f2c',
		workflowId: 'wf_1',
		workflowName: 'Order lifecycle',
		spaceId: 'sp',
		spacePath: '',
		startedBy: 'Shopify',
		startedAt: '2026-11-30T10:58:00Z',
		durationMs: 0,
		status: 'failed',
		statusText: '',
		decisionId: null,
		runLabel: 'ORD-1001',
		...over
	};
}

const HELD =
	"The run never started: run label 'ORD-1001' is held by run run_holder, and this workflow does not start another run for a label while one holds it";
const USED =
	"The run never started: a run with label 'welcome-c-2291' has completed, and this workflow completes each label once";

describe('turned away', () => {
	it('reads the refusal the server reports, with the run that held the label', () => {
		expect(turnedAway(run({ statusText: HELD }))).toEqual({
			why: 'held',
			label: 'ORD-1001',
			holder: 'run_holder'
		});
		expect(turnedAway(run({ statusText: USED, runLabel: null }))).toEqual({
			why: 'used',
			label: 'welcome-c-2291',
			holder: null
		});
	});

	it('takes terminationType when the list sends it, and the label from the run', () => {
		expect(turnedAway(run({ terminationType: 'label_refused', statusText: 'Failed' }))).toEqual({
			why: 'held',
			label: 'ORD-1001',
			holder: null
		});
	});

	it('is not a real failure, and a real failure is not turned away', () => {
		expect(isTurnedAway(run({ statusText: 'Failed at step 3: timeout' }))).toBe(false);
		expect(isTurnedAway(run({ status: 'running', statusText: HELD }))).toBe(false);
		expect(isTurnedAway(run({ statusText: HELD }))).toBe(true);
	});

	it('says why in a sentence, never naming a run by its id', () => {
		const held = turnedAway(run({ statusText: HELD }))!;
		const used = turnedAway(run({ statusText: USED, runLabel: 'welcome-c-2291' }))!;
		expect(turnedAwayReason(held)).toBe('ORD-1001 was in use by another run');
		expect(turnedAwayReason(used, '2026-11-12T09:00:00Z', TZ)).toBe(
			'welcome-c-2291 already ran, on 12 Nov'
		);
		expect(turnedAwayReason(used)).toBe('welcome-c-2291 already ran');
		expect(turnedAwayEnded(held)).toBe('Turned away: label in use');
		expect(turnedAwayEnded(used)).toBe('Turned away: label already done');

		const other = { startedBy: 'Shopify', startedAt: '2026-11-30T10:52:00Z' };
		const text = turnedAwayExplanation(held, other, TZ, NOW);
		expect(text).toBe(
			'Turned away because ORD-1001 was already being worked on, by a run Shopify started at 10:52. This workflow turns away a second run for the same label while one is in progress. Nothing ran and nothing changed. This is not a failure of the workflow.'
		);
		expect(text).not.toContain('run_holder');
		expect(
			turnedAwayExplanation(used, { startedBy: 'manual', startedAt: '2026-11-12T09:00:00Z' }, TZ)
		).toContain('welcome-c-2291 already ran, on 12 Nov. This workflow runs each label only once');
	});
});

describe('waiting its turn', () => {
	it('is the waiting_for_label phase', () => {
		expect(isWaitingTurn(run({ status: 'running', executionPhase: 'waiting_for_label' }))).toBe(
			true
		);
		expect(isWaitingTurn(run({ status: 'running', executionPhase: 'running' }))).toBe(false);
		expect(isWaitingTurn(run({ status: 'running' }))).toBe(false);
	});

	it('names its place in line behind the run it waits for', () => {
		const holder = { startedAt: '2026-11-30T10:58:00Z' };
		expect(waitingLine(holder, 0, TZ, NOW)).toBe('Behind the 10:58 run · 1st in line');
		expect(waitingLine(holder, 2, TZ, NOW)).toBe('Behind the 10:58 run · 3rd in line');
		expect(waitingLine(null, 1, TZ, NOW)).toBe('2nd in line');
	});

	it("explains itself in run detail's words", () => {
		const holder = { startedBy: 'Shopify', startedAt: '2026-11-30T10:58:00Z' };
		expect(waitingExplanation('order-4711', holder, 0, TZ, NOW)).toBe(
			'Waiting its turn: order-4711 is being worked on by the run Shopify started at 10:58. This run is next. It starts when they finish, with the data they leave. Waiting has no time limit.'
		);
		expect(waitingExplanation('order-4711', null, 2, TZ, NOW)).toContain(
			'by another run. 2 runs are ahead of it.'
		);
		expect(holderWords({ ...holder, status: 'running' }, TZ, NOW)).toBe(
			'The run Shopify started at 10:58, still running'
		);
	});
});

describe('runs in words', () => {
	it('names who started a run and when, not its id', () => {
		expect(
			runPhrase(
				{ startedBy: 'manual', startedAt: '2026-11-30T10:58:00Z' },
				{ timeZone: TZ, now: NOW }
			)
		).toBe('the run started by hand at 10:58');
		expect(
			runPhrase(
				{ startedBy: 'schedule', startedAt: '2026-11-12T09:00:00Z' },
				{ timeZone: TZ, now: NOW }
			)
		).toBe('the run the schedule started on 12 Nov at 09:00');
		expect(starterWords('webhook')).toBe('a start address');
		expect(starterWords('child_run')).toBe('another workflow');
		expect(starterColumn({ startedBy: 'schedule' })).toBe('Schedule');
		expect(starterColumn({ startedBy: 'webhook' })).toBe('Start address');
		expect(starterColumn({ startedBy: 'manual' })).toBe('By hand');
		expect(starterColumn({ startedBy: 'manual', startedByUser: 'u_unknown' })).toBe('Someone');
		expect(shortRunName({ startedAt: '2026-11-29T08:05:00Z' }, TZ, NOW)).toBe(
			'the 29 Nov 08:05 run'
		);
	});

	it('counts places in line', () => {
		expect([1, 2, 3, 4, 11, 12, 13, 21, 22, 103].map(ordinal)).toEqual([
			'1st',
			'2nd',
			'3rd',
			'4th',
			'11th',
			'12th',
			'13th',
			'21st',
			'22nd',
			'103rd'
		]);
	});

	it("links a label to its record's page", () => {
		expect(recordHref('wf_1', 'order 47/11')).toBe('/workflows/wf_1/records/order%2047%2F11');
	});
});

describe("Activity's Turned away filter", () => {
	it('asks the server for turned_away directly and keeps turned-away runs out of Failed', () => {
		const away = run({ statusText: HELD });
		const failed = run({ statusText: 'Failed at step 2' });
		expect(serverShow('turned_away')).toBe('turned_away');
		expect(serverShow('evals')).toBe('all');
		expect(serverShow('failed')).toBe('failed');
		expect(keepForShow(away, 'failed')).toBe(false);
		expect(keepForShow(failed, 'failed')).toBe(true);
		expect(keepForShow(away, 'turned_away')).toBe(true);
		expect(keepForShow(failed, 'turned_away')).toBe(false);
		expect(keepForShow(away, 'all')).toBe(true);
	});
});
