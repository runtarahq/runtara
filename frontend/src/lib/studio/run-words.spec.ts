import { describe, expect, it } from 'vitest';
import type { RunStep } from '#lib/api/types.js';
import {
	compactValue,
	errorLine,
	readRunStep,
	returnedLine,
	runName,
	runReach,
	runStatusWords,
	runWhen,
	runWho,
	stepTime,
	valueLine,
	valueRows,
	stepInputs,
	stepOutputs
} from './run-words';
import type { FlowEdge, FlowGraphView, FlowNode } from './types';

function step(over: Partial<RunStep> = {}): RunStep {
	return {
		stepId: 's',
		number: 1,
		stepName: 's',
		stepType: 'Log',
		kindLabel: 'Log',
		named: true,
		status: 'completed',
		startedAt: null,
		durationMs: 240,
		inputs: null,
		outputs: null,
		error: null,
		connection: null,
		attempts: [],
		...over
	};
}

describe('naming a run (01: who started it and when, never its id)', () => {
	it('says who started it', () => {
		expect(runWho({ startedBy: 'Manual' })).toBe('started by hand');
		expect(runWho({ startedBy: '' })).toBe('started by hand');
		expect(runWho({ startedBy: 'Started by hand' })).toBe('started by hand');
		expect(runWho({ startedBy: 'Lena' })).toBe('started by Lena');
		expect(runWho({ startedBy: 'Schedule' })).toBe('started on schedule');
		expect(runWho({ startedBy: 'Every hour' })).toBe('every hour');
		expect(runWho({ startedBy: 'From Operations · return approved' })).toBe(
			'from Operations · return approved'
		);
	});

	it('says when: today, yesterday, else the date', () => {
		const now = new Date(2026, 10, 30, 15, 0).getTime();
		expect(runWhen(new Date(2026, 10, 30, 11, 21).toISOString(), now)).toBe('today 11:21');
		expect(runWhen(new Date(2026, 10, 29, 9, 0).toISOString(), now)).toBe('yesterday 09:00');
		expect(runWhen(new Date(2026, 10, 27, 8, 5).toISOString(), now)).toBe('27 Nov 08:05');
		expect(runWhen('not a date', now)).toBe('');
		// In the workspace's zone: the same instant is yesterday in UTC and today in Berlin.
		const nowUtc = Date.parse('2026-12-01T00:10:00Z');
		expect(runWhen('2026-11-30T23:30:00Z', nowUtc, 'UTC')).toBe('yesterday 23:30');
		expect(runWhen('2026-11-30T23:30:00Z', nowUtc, 'Europe/Berlin')).toBe('today 00:30');
	});

	it('names it by when and who, or its label', () => {
		const now = new Date(2026, 10, 30, 15, 0).getTime();
		const startedAt = new Date(2026, 10, 30, 11, 21).toISOString();
		expect(runName({ startedBy: 'Manual', startedAt }, now)).toBe('Today 11:21 · started by hand');
		expect(runName({ startedBy: 'Manual', startedAt, runLabel: 'Order 1042' }, now)).toBe(
			'Today 11:21 · Order 1042'
		);
	});

	it('words a run status as a dot and a word', () => {
		expect(runStatusWords('completed')).toEqual({ tone: 'ok', text: 'Finished' });
		expect(runStatusWords('failed')).toEqual({ tone: 'failed', text: 'Failed' });
		expect(runStatusWords('something_new')).toEqual({ tone: 'muted', text: 'Something new' });
	});
});

describe('a step in a run, in one line', () => {
	it('gives its time, else its status', () => {
		expect(stepTime(step({ durationMs: 240 }))).toBe('240 ms');
		expect(stepTime(step({ durationMs: 1500 }))).toBe('1.5 s');
		expect(stepTime(step({ durationMs: null }))).toBe('Finished');
		expect(stepTime(step({ status: 'failed', durationMs: 30_000 }))).toBe('Failed · 30 s');
		expect(stepTime(step({ status: 'running' }))).toBe('Running');
		expect(stepTime(step({ status: 'suspended', durationMs: null }))).toBe('Waiting');
	});

	it('says what it returned, its error, or that nothing was recorded', () => {
		expect(returnedLine(step({ outputs: { ok: true } }))).toBe('Returned ok: true');
		expect(returnedLine(step({ outputs: { a: 1, b: 'x', c: [1, 2], d: null } }))).toBe(
			'Returned a: 1, b: x, c: 2 items, +1'
		);
		expect(returnedLine(step({ outputs: 42 }))).toBe('Returned 42');
		// The server's step record around the value is not what the step returned.
		expect(
			returnedLine(
				step({ outputs: { outputs: { saved: true }, stepId: 'save', stepType: 'SetState' } })
			)
		).toBe('Returned saved: true');
		expect(returnedLine(step({ outputs: null }))).toBe('Nothing recorded');
		expect(returnedLine(step({ outputs: {} }))).toBe('Nothing recorded');
		expect(
			returnedLine(step({ status: 'failed', error: { message: 'Timed out\n after 30 s' } }))
		).toBe('Timed out after 30 s');
		expect(returnedLine(step({ status: 'failed', error: null }))).toBe('Failed');
	});

	it('keeps values short and real', () => {
		expect(compactValue('x'.repeat(60), 10)).toBe(`${'x'.repeat(9)}…`);
		expect(compactValue({ a: 1, b: 2, c: 3, d: 4 })).toBe('{a, b, c, …}');
		expect(valueLine(undefined)).toBe('Nothing recorded');
		expect(errorLine('')).toBe('');
		expect(
			errorLine('{"code":"ERR","message":"Simulated order check failed","category":"permanent"}')
		).toBe('Simulated order check failed (ERR)');
		expect(valueRows({ sku: 'A1', qty: 3, meta: { x: 1 } })).toEqual([
			{ key: 'sku', value: 'A1' },
			{ key: 'qty', value: '3' },
			{ key: 'meta', value: '{"x":1}' }
		]);
		expect(valueRows(null)).toEqual([]);
		expect(valueRows('hello')).toEqual([{ key: '', value: 'hello' }]);
	});
});

describe('the way a run took', () => {
	function node(id: string, kind: FlowNode['kind'], over: Partial<FlowNode> = {}): FlowNode {
		return {
			id,
			kind,
			label: id,
			span: { start: 0, end: 0, startLine: 1, startCol: 1, endLine: 1, endCol: 1 },
			detail: { kind: 'merge' } as FlowNode['detail'],
			...over
		};
	}
	function edge(
		from: string,
		to: string,
		kind: FlowEdge['kind'] = 'next',
		label?: string
	): FlowEdge {
		return { id: `${from}->${to}`, from, to, kind, label };
	}

	// start → log-a → if → (true) log-b → merge → finish; (false) → merge
	const graph: FlowGraphView = {
		workflowName: 'W',
		config: {} as FlowGraphView['config'],
		nodes: [
			node('start', 'Start'),
			node('log-a', 'Log', { runtimeStepId: 'log-a' }),
			node('if', 'If', { runtimeStepId: 'cond_1' }),
			node('log-b', 'Log', { runtimeStepId: 'log-b', parentId: 'if' }),
			node('log-c', 'Log', { runtimeStepId: 'log-c', parentId: 'if' }),
			node('merge', 'Merge'),
			node('finish', 'Finish')
		],
		edges: [
			edge('start', 'log-a'),
			edge('log-a', 'if'),
			edge('if', 'log-b', 'branch', 'true'),
			edge('if', 'log-c', 'branch', 'false'),
			edge('log-b', 'merge', 'join'),
			edge('log-c', 'merge', 'join'),
			edge('merge', 'finish')
		]
	};

	const lookupFrom = (steps: Record<string, RunStep>) => (n: FlowNode) => readRunStep(steps, n);

	it('reaches what has a record and what lines lead to; fades the branch not taken', () => {
		const reach = runReach(graph, lookupFrom({ 'log-a': step(), 'log-b': step() }), true);
		expect(reach.nodes).toEqual({
			start: true,
			'log-a': true,
			if: true,
			'log-b': true,
			'log-c': false,
			merge: true,
			finish: true
		});
		expect(reach.edges['if->log-b']).toBe(true);
		expect(reach.edges['if->log-c']).toBe(false);
		expect(reach.edges['log-c->merge']).toBe(false);
		expect(reach.edges['merge->finish']).toBe(true);
	});

	it('stops at a failed step and leaves Done unreached until the run finishes', () => {
		const reach = runReach(graph, lookupFrom({ 'log-a': step({ status: 'failed' }) }), false);
		expect(reach.nodes['log-a']).toBe(true);
		expect(reach.nodes.if).toBe(false);
		expect(reach.nodes.finish).toBe(false);
		expect(reach.edges['log-a->if']).toBe(false);
	});

	it('follows the way a branch recorded it took', () => {
		const onlyEnds: FlowGraphView = {
			...graph,
			nodes: [
				node('start', 'Start'),
				node('if', 'If', { runtimeStepId: 'cond_1' }),
				node('yes', 'Finish'),
				node('no', 'Finish')
			],
			edges: [
				edge('start', 'if'),
				edge('if', 'yes', 'branch', 'true'),
				edge('if', 'no', 'branch', 'false')
			]
		};
		const reach = runReach(
			onlyEnds,
			lookupFrom({ cond_1: step({ outputs: { result: false } }) }),
			true
		);
		expect(reach.nodes.yes).toBe(false);
		expect(reach.nodes.no).toBe(true);
	});

	it('reads a node’s record by its own id, then the ids it may run under', () => {
		const s = step();
		expect(
			readRunStep({ 'finish-2': s }, { runtimeStepId: 'finish-3', altRuntimeStepIds: ['finish-2'] })
		).toBe(s);
		expect(readRunStep(new Map([['a', s]]), { runtimeStepId: 'a' })).toBe(s);
		expect(readRunStep(null, { runtimeStepId: 'a' })).toBeUndefined();
	});

	it("leaves the engine's own fields out of what a step got and returned", () => {
		expect(
			stepOutputs({
				outputs: { duration_ms: 4000, stepId: 'travelled', stepName: 'Unnamed' }
			})
		).toEqual({ duration_ms: 4000 });
		expect(
			stepInputs({
				inputs: { poll_interval_ms: 1000, signal_id: 'x', response_schema: {}, timeout_ms: 5 }
			})
		).toEqual({ timeout_ms: 5 });
		expect(stepInputs({ inputs: { condition: 'evaluating' } })).toBeNull();
		expect(stepInputs({ inputs: { qty: 2 } })).toEqual({ qty: 2 });
	});
});
