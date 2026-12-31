import { describe, expect, it } from 'vitest';
import type { RunDetail, RunStep } from '#lib/api/types.js';
import {
	defaultStep,
	explanation,
	isJsonText,
	stepKey,
	stepTitle,
	structuredWords,
	timeline
} from './run';

const step = (
	n: number,
	status: RunStep['status'],
	startedAt: string | null,
	durationMs: number | null
): RunStep => ({
	stepId: `s${n}`,
	number: n,
	stepName: `Step ${n}`,
	stepType: 'Http',
	kindLabel: 'HTTP',
	status,
	startedAt,
	durationMs,
	inputs: null,
	outputs: null,
	error: null,
	connection: null,
	attempts: [],
	named: true
});
const run = (p: Partial<RunDetail>): RunDetail => ({
	id: 'r',
	workflowId: 'w',
	workflowName: 'W',
	spaceId: 's',
	spacePath: '',
	startedBy: '',
	startedAt: '2026-11-26T08:00:00Z',
	durationMs: 1,
	status: 'failed',
	statusText: '',
	decisionId: null,
	version: 1,
	startedByAt: '',
	failedStep: 3,
	retriedAt: null,
	retriedFromStep: null,
	runLabel: null,
	parentInstanceId: null,
	executionPhase: null,
	suspensionReason: null,
	terminationType: null,
	queueDurationSeconds: null,
	processingOverheadSeconds: null,
	maxMemoryMb: null,
	guestOutput: null,
	state: null,
	stateUpdatedAt: null,
	...p
});
const steps = [1, 2, 3, 4, 5, 6].map((n) =>
	step(
		n,
		n < 3 ? 'completed' : n === 3 ? 'failed' : 'not_run',
		n <= 3 ? `2026-11-26T08:00:0${n}Z` : null,
		500
	)
);
const hhmm = (iso: string) => iso.slice(11, 16);

describe('run detail', () => {
	it('explains a failed run before the retry', () => {
		expect(explanation(run({}), steps, hhmm)?.text).toBe(
			'Steps 1 and 2 are saved. Retrying starts at step 3 with exactly the same data; nothing before it runs again.'
		);
		expect(explanation(run({ failedStep: 1 }), steps, hhmm)?.text).toBe(
			'Retrying starts at step 1 with exactly the same data.'
		);
		expect(explanation(run({ failedStep: 5 }), steps, hhmm)?.text).toMatch(
			/^Steps 1–4 are saved\./
		);
	});
	it('explains a permission refusal without suggesting a retry will succeed', () => {
		const blockedSteps = steps.map((s) =>
			s.number === 3
				? {
						...s,
						error: JSON.stringify({
							code: 'CONNECTION_DENIED',
							message: "Run permissions do not allow access to connection 'conn-1'",
							category: 'permanent'
						})
					}
				: s
		);
		expect(explanation(run({ failedStep: 3 }), blockedSteps, hhmm)).toEqual({
			tone: 'plain',
			text: "Step 3 was blocked by this run's permissions (connection blocked by run permissions). Retrying with the same permissions will be blocked again."
		});
	});
	it('explains a finished retry, in green', () => {
		const e = explanation(
			run({
				status: 'completed',
				failedStep: null,
				retriedFromStep: 3,
				retriedAt: '2026-11-26T09:14:00Z'
			}),
			steps,
			hhmm
		);
		expect(e).toEqual({
			tone: 'ok',
			text: 'Finished. Steps 1 and 2 ran once, at 08:00. Steps 3–6 ran when you retried at 09:14 — nothing before step 3 ran again.'
		});
	});
	it('has nothing to explain for a plain finished run', () => {
		expect(explanation(run({ status: 'completed', failedStep: null }), steps, hhmm)).toBeNull();
	});
	it('selects the failed step by default', () => {
		expect(defaultStep(steps)?.number).toBe(3);
	});
	it('places timeline bars by start and duration; steps not run have none', () => {
		const t = timeline(steps);
		expect(t.get('s1')!.left).toBe(0);
		expect(t.get('s3')!.left).toBeGreaterThan(t.get('s2')!.left);
		expect(t.has('s4')).toBe(false);
	});
	it('keys timeline and defaultStep by stepKey across duplicate stepIds in loop scopes', () => {
		const scoped: RunStep[] = [
			{
				...step(1, 'failed', '2026-11-26T08:00:00Z', 1000),
				stepId: 'turns',
				stepType: 'While'
			},
			{
				...step(2, 'completed', '2026-11-26T08:00:00Z', 400),
				stepId: 'turn',
				scopeId: 'turns~0',
				iterationIndex: 0
			},
			{
				...step(2, 'failed', '2026-11-26T08:00:01Z', 600),
				stepId: 'turn',
				scopeId: 'turns~1',
				iterationIndex: 1
			}
		];
		expect(stepKey(scoped[0])).toBe('turns');
		expect(stepKey(scoped[1])).toBe('turn@turns~0');
		expect(stepKey(scoped[2])).toBe('turn@turns~1');
		const t = timeline(scoped);
		expect(t.get('turn@turns~0')?.left).toBe(0);
		expect(t.get('turn@turns~1')?.left).toBeGreaterThan(0);
		expect(defaultStep(scoped)?.scopeId).toBe('turns~1');
	});
});

describe('stepTitle', () => {
	it('names an unnamed step by its kind, whatever its id looks like', () => {
		const s = { ...step(1, 'completed', null, null), stepId: 'call-1', stepName: 'call-1' };
		expect(stepTitle({ ...s, named: false })).toBe('HTTP');
		expect(stepTitle({ ...s, stepId: 'order-total', stepName: 'order-total', named: false })).toBe(
			'HTTP'
		);
	});

	it("keeps a named step's own name, even one shaped like a generated id", () => {
		const s = { ...step(1, 'completed', null, null), stepId: 'cond-1', stepName: 'cond-1' };
		expect(stepTitle({ ...s, named: true })).toBe('cond-1');
		expect(stepTitle({ ...s, stepId: 'fetch', stepName: 'Fetch orders' })).toBe('Fetch orders');
	});
});

describe('structuredWords (SYN-985)', () => {
	it('reads the words out of a structured result, with its code', () => {
		expect(
			structuredWords(JSON.stringify({ message: 'upstream returned 502', code: 'HTTP_ERROR' }))
		).toBe('Upstream returned 502 (HTTP_ERROR)');
		expect(structuredWords(JSON.stringify({ error: { message: 'no route to host' } }))).toBe(
			'No route to host'
		);
		expect(structuredWords(JSON.stringify({ reason: 'Bad gateway' }))).toBe('Bad gateway');
	});

	it('says nothing for JSON that carries no words, and for text that is not JSON', () => {
		expect(
			structuredWords(
				JSON.stringify({
					agentId: 'http',
					capabilityId: 'http-request',
					attributes: { url: 'https://example.test' }
				})
			)
		).toBeNull();
		expect(structuredWords(JSON.stringify([1, 2, 3]))).toBeNull();
		expect(structuredWords('HTTP 502: Bad Gateway')).toBeNull();
		expect(structuredWords('')).toBeNull();
		expect(structuredWords(null)).toBeNull();
	});

	it('tells structured data apart from words', () => {
		expect(isJsonText('{"a":1}')).toBe(true);
		expect(isJsonText('[1,2]')).toBe(true);
		expect(isJsonText('not json {oops')).toBe(false);
		expect(isJsonText('502 Bad Gateway')).toBe(false);
	});
});
