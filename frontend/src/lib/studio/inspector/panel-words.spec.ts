import { afterEach, describe, expect, it, vi } from 'vitest';
import type { FlowGraphView, FlowNode } from '../types';
import {
	actionWords,
	connectionTypesWords,
	fieldWords,
	createAutoApply,
	durationParts,
	durationToMs,
	editHasChanges,
	isDurationExpression,
	lifetimeWords,
	literalText,
	nextTargets,
	parseMs,
	readPath,
	stepOutputs,
	textLiteral,
	triesWords,
	valueWords
} from './panel-words';
import { durationWords } from '../words';

function node(partial: Partial<FlowNode> & Pick<FlowNode, 'id' | 'kind' | 'detail'>): FlowNode {
	return {
		label: partial.id,
		span: { start: 0, end: 0, startLine: 1, startCol: 1, endLine: 1, endCol: 1 },
		...partial
	};
}

function graph(nodes: FlowNode[], extra: Partial<FlowGraphView> = {}): FlowGraphView {
	return {
		workflowName: 'Spec',
		config: { rateLimitBudgetMs: 50 },
		nodes,
		edges: [],
		...extra
	};
}

describe('panel-words: durations', () => {
	it('splits milliseconds into the largest unit that keeps a short number', () => {
		expect(durationParts(60_000)).toEqual({ amount: '1', unit: 'minutes' });
		expect(durationParts(7_200_000)).toEqual({ amount: '2', unit: 'hours' });
		expect(durationParts(1500)).toEqual({ amount: '1.5', unit: 'seconds' });
		expect(durationParts(90_000)).toEqual({ amount: '90', unit: 'seconds' });
		expect(durationParts(50)).toEqual({ amount: '50', unit: 'milliseconds' });
		expect(durationParts(null)).toEqual({ amount: '', unit: 'seconds' });
	});

	it('round-trips through human units back to milliseconds', () => {
		for (const ms of [1000, 1500, 60_000, 90_000, 3_600_000, 7_200_000, 50, 250]) {
			const { amount, unit } = durationParts(ms);
			expect(durationToMs(amount, unit)).toBe(ms);
		}
		expect(durationToMs('2', 'minutes')).toBe(120_000);
		expect(durationToMs('1,5', 'seconds')).toBe(1500);
		expect(durationToMs('', 'minutes')).toBeNull();
		expect(durationToMs('abc', 'minutes')).toBeNull();
	});

	it('tells a plain number of milliseconds from a duration written as code', () => {
		expect(parseMs('60000')).toBe(60_000);
		expect(parseMs(' 250 ')).toBe(250);
		expect(parseMs('(* 60 1000)')).toBeNull();
		expect(isDurationExpression('(* 60 1000)')).toBe(true);
		expect(isDurationExpression('60000')).toBe(false);
		expect(isDurationExpression('')).toBe(false);
	});

	it('summarises the If it fails policy in words', () => {
		expect(triesWords({ durationWords })).toBe('stops the run');
		expect(
			triesWords({ maxRetries: 2, retryDelayMs: 5000, timeoutMs: 60_000, durationWords })
		).toBe('2 retries · 5 seconds apart · up to 1 minute');
		expect(triesWords({ maxRetries: 1, durationWords })).toBe('1 retry');
	});
});

describe("panel-words: a run's longest life", () => {
	it('says :max-lifetime in words, singular and plural', () => {
		expect(lifetimeWords('30d')).toBe('30 days');
		expect(lifetimeWords('1w')).toBe('1 week');
		expect(lifetimeWords('90s')).toBe('90 seconds');
		expect(lifetimeWords('1y')).toBe('1 year');
	});

	it('shows anything else as written, and nothing when absent', () => {
		expect(lifetimeWords('soon')).toBe('soon');
		expect(lifetimeWords('  ')).toBeNull();
		expect(lifetimeWords(undefined)).toBeNull();
	});
});

describe('panel-words: text without code quotes', () => {
	it('reads a string literal as text and writes it back', () => {
		expect(literalText('"gpt-4o-mini"')).toBe('gpt-4o-mini');
		expect(literalText('"Line one\\nsaid \\"hi\\""')).toBe('Line one\nsaid "hi"');
		expect(literalText('(str "a" b)')).toBeNull();
		expect(literalText('modelName')).toBeNull();
		expect(literalText('')).toBe('');
		const text = 'Say "hi"\nand a \\ slash';
		expect(literalText(textLiteral(text))).toBe(text);
	});

	it('shows recorded values in words', () => {
		expect(valueWords('Order 7')).toBe('Order 7');
		expect(valueWords(true)).toBe('yes');
		expect(valueWords(false)).toBe('no');
		expect(valueWords(null)).toBe('empty');
		expect(valueWords({ a: 1 })).toBe('{"a":1}');
		expect(valueWords('x'.repeat(100), 10)).toHaveLength(10);
		expect(readPath({ a: { b: 2 } }, ['a', 'b'])).toBe(2);
		expect(readPath({ a: 1 }, ['a', 'b'])).toBeUndefined();
	});
});

describe('panel-words: connection types', () => {
	it("names the connections an action takes by runtara's own names, and nothing without", () => {
		expect(connectionTypesWords(undefined)).toBeNull();
		expect(connectionTypesWords([])).toBeNull();
		expect(
			connectionTypesWords([{ integrationId: 'anthropic_api_key', displayName: 'Anthropic' }])
		).toBe('Takes a connection of type Anthropic.');
		expect(
			connectionTypesWords([
				{ integrationId: 'anthropic_api_key', displayName: 'Anthropic' },
				{ integrationId: 'mistral_api_key', displayName: 'Mistral' },
				{ integrationId: 'openai_compatible', displayName: 'OpenAI-compatible API' }
			])
		).toBe('Takes a connection of type Anthropic, Mistral or OpenAI-compatible API.');
	});
});

describe('panel-words: outputs and next', () => {
	it('names outputs from response fields, or what later steps read', () => {
		const wait = node({
			id: 'wait',
			kind: 'WaitForSignal',
			detail: {
				kind: 'waitForSignal',
				breakpoint: false,
				responseSchema: { approved: { type: 'boolean' } }
			}
		});
		expect(stepOutputs(wait, graph([wait]))).toEqual([{ name: 'approved', path: ['approved'] }]);

		const log = node({
			id: 'log',
			kind: 'Log',
			detail: { kind: 'log', level: 'info', message: '"m"', breakpoint: false }
		});
		expect(stepOutputs(log, graph([log]))).toEqual([{ name: 'result', path: [] }]);
		const read = graph([log], {
			dataFlowEdges: [
				{
					id: 'e1',
					fromNodeId: 'log',
					toNodeId: 'x',
					binding: 'res',
					kind: 'binding',
					paths: [['total'], ['sku', 'id']]
				}
			]
		});
		expect(stepOutputs(log, read).map((o) => o.name)).toEqual(['total', 'sku']);

		const start = node({
			id: 'start',
			kind: 'Start',
			detail: { kind: 'start', dataParam: 'data' }
		});
		const withInputs = graph([start], {
			config: { rateLimitBudgetMs: 50, inputs: { sku: { type: 'string' } } }
		});
		expect(stepOutputs(start, withInputs).map((o) => o.name)).toEqual(['sku']);
	});

	it('lists where a step goes in words, through joins', () => {
		const iff = node({
			id: 'low-stock',
			kind: 'If',
			detail: { kind: 'if', condExpr: 'x', hasElse: true }
		});
		const wait = node({
			id: 'inventory-approval',
			kind: 'WaitForSignal',
			detail: { kind: 'waitForSignal', breakpoint: false }
		});
		const merge = node({
			id: 'merge-1',
			kind: 'Merge',
			detail: { kind: 'merge', branchOwnerId: 'low-stock' }
		});
		const done = node({
			id: 'finish',
			kind: 'Finish',
			detail: { kind: 'finish', returnExpr: 'x' }
		});
		const g = graph([iff, wait, merge, done], {
			edges: [
				{ id: 'a', from: 'low-stock', to: 'inventory-approval', kind: 'branch', label: 'true' },
				{ id: 'b', from: 'low-stock', to: 'merge-1', kind: 'branch', label: 'false' },
				{ id: 'c', from: 'merge-1', to: 'finish', kind: 'next' }
			]
		});
		expect(nextTargets(iff, g)).toEqual([
			{ id: 'inventory-approval', label: 'Inventory approval', way: 'Yes' },
			{ id: 'finish', label: 'Done', way: 'No' }
		]);
	});
});

describe('panel-words: edits that apply as they are made', () => {
	afterEach(() => {
		vi.useRealTimers();
	});

	it('knows an edit with nothing in it', () => {
		expect(editHasChanges(null)).toBe(false);
		expect(editHasChanges({ op: 'updateStepConfig', nodeId: 'a' })).toBe(false);
		expect(editHasChanges({ op: 'updateStepConfig', nodeId: 'a', message: '"x"' })).toBe(true);
		expect(editHasChanges({ op: 'updateReturnExpr', exprSource: 'x' })).toBe(true);
	});

	it('debounces while typing, applies at once on flush, and never on cancel', async () => {
		vi.useFakeTimers();
		const apply = vi.fn();
		const auto = createAutoApply(apply, 600);

		auto.schedule();
		auto.schedule();
		vi.advanceTimersByTime(599);
		expect(apply).not.toHaveBeenCalled();
		vi.advanceTimersByTime(1);
		await vi.runAllTimersAsync();
		expect(apply).toHaveBeenCalledTimes(1);

		auto.schedule();
		await auto.flush();
		expect(apply).toHaveBeenCalledTimes(2);
		vi.advanceTimersByTime(1000);
		expect(apply).toHaveBeenCalledTimes(2);

		auto.schedule();
		auto.cancel();
		vi.advanceTimersByTime(1000);
		expect(apply).toHaveBeenCalledTimes(2);
	});

	it('runs one apply at a time and once more for a request made meanwhile', async () => {
		let release!: () => void;
		let calls = 0;
		const auto = createAutoApply(() => {
			calls += 1;
			if (calls === 1) return new Promise<void>((r) => (release = r));
		});
		const first = auto.flush();
		void auto.flush();
		void auto.flush();
		expect(calls).toBe(1);
		release();
		await first;
		expect(calls).toBe(2);
	});
});

describe('action and field names (SYN-975)', () => {
	it('prefers the catalog display name, else the name in words, never snake_case', () => {
		expect(actionWords({ id: 'chat_completion', name: 'chat_completion' })).toBe('Chat completion');
		expect(
			actionWords({ id: 'http-request', name: 'http_request', displayName: 'Send a request' })
		).toBe('Send a request');
		expect(fieldWords({ name: 'base_url' })).toBe('Base URL');
		expect(fieldWords({ name: 'system_prompt', displayName: 'Instructions' })).toBe('Instructions');
	});
});
