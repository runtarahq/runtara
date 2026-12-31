import { describe, expect, it, vi } from 'vitest';
import type { FlowEdge, FlowNode, FlowNodeDetail } from '../types';

// The catalog as the server answered it: only what a test loads into it.
const catalog = vi.hoisted(() => ({
	capabilities: new Map<string, { displayName?: string }>(),
	agents: new Map<string, string>()
}));
vi.mock('../catalog', () => ({
	capabilityInfo: (agentId: string, capabilityId: string) =>
		catalog.capabilities.get(`${agentId}/${capabilityId}`) ?? null,
	agentName: (agentId: string) => catalog.agents.get(agentId) ?? null
}));
import {
	branchPillWords,
	cardName,
	cardSettings,
	catchWords,
	conditionWords,
	finishReturnsWords,
	mapLiteralKeys,
	slotReturnWords,
	startsWithWords
} from './card-words';
import { clearOfPills, dataFlowArc, dataFlowFieldWords } from './edges/dataflow-path';

const span = { start: 0, end: 0, startLine: 1, startCol: 1, endLine: 1, endCol: 1 };
const node = (
	id: string,
	kind: FlowNode['kind'],
	detail: FlowNodeDetail,
	label = id
): FlowNode => ({ id, kind, label, span, detail });
const edge = (slot: string, label?: string): FlowEdge => ({
	id: `e-${slot}`,
	from: 'b',
	to: 'x',
	kind: 'branch',
	label,
	insertAnchor: { kind: 'intoSlot', containerNodeId: 'b', slot }
});

describe('card words (rule 2: settings by a fixed rule, never code)', () => {
	it('puts simple conditions in words and names anything else for what it is', () => {
		expect(conditionWords('(= (:category err) "transient")')).toBe('category is transient');
		expect(conditionWords('(>= (:amount data) 1000)')).toBe('amount is at least 1000');
		expect(conditionWords('(< idx 2)')).toBe('idx is less than 2');
		expect(conditionWords('low-stock')).toBe('low-stock is true');
		expect(conditionWords('(some-fn (:a x) [1 2])')).toBeNull();
		expect(catchWords('(= (:category err) "transient")', false, 1)).toBe(
			'If it fails · when category is transient'
		);
		expect(catchWords('(re-find #"x" (:message err))', false, 1)).toBe(
			'If it fails · when a condition holds'
		);
		expect(catchWords(undefined, true, 0)).toBe('If it fails');
		expect(catchWords(undefined, true, 2)).toBe('If it fails · otherwise');
	});

	it('names the ways: Yes / No, numbered conditions, route values, Otherwise', () => {
		const iff = node(
			'if:1',
			'If',
			{ kind: 'if', condExpr: 'low-stock', hasElse: true },
			'If low-stock'
		);
		expect(branchPillWords(edge('then', 'true'), iff)).toBe('Yes');
		expect(branchPillWords(edge('else', 'false'), iff)).toBe('No');
		const cond = node('tier', 'Cond', {
			kind: 'cond',
			arms: [{ testExpr: '(>= (:amount data) 1000)' }, { testExpr: '(pos? x)' }],
			hasElse: true
		});
		expect(branchPillWords(edge('arm:0', '(>= (:amount data) 1000)'), cond)).toBe(
			'1 · when amount is at least 1000'
		);
		expect(branchPillWords(edge('arm:1', '(pos? x)'), cond)).toBe('2 · when a condition holds');
		expect(branchPillWords(edge('else', 'else'), cond)).toBe('Otherwise');
		const cas = node('c', 'Case', {
			kind: 'case',
			scrutineeExpr: '(:mode data)',
			arms: [{ matchValue: 'fast' }, { matchValue: 2 }],
			hasElse: true
		});
		expect(branchPillWords(edge('arm:0', '"fast"'), cas)).toBe('fast');
		expect(branchPillWords(edge('arm:1', '2'), cas)).toBe('2');
		expect(branchPillWords(edge('else', 'else'), cas)).toBe('Otherwise');
	});

	it('names cards by what the author wrote, never by namespace or generated label', () => {
		expect(
			cardName(
				node('log-stock-check', 'Log', {
					kind: 'log',
					level: 'info',
					message: '"x"',
					breakpoint: false
				})
			)
		).toBe('Log stock check');
		expect(
			cardName(node('start', 'Start', { kind: 'start', dataParam: 'data' }, 'workflow.main'))
		).toBe('Starts');
		expect(
			cardName(node('finish', 'Finish', { kind: 'finish', returnExpr: 'nil' }, 'Output'))
		).toBe('Done');
		expect(
			cardName(
				node('if:1', 'If', { kind: 'if', condExpr: 'low-stock', hasElse: true }, 'If low-stock')
			)
		).toBe('Yes / no');
		expect(
			cardName({
				...node('try-1', 'Try', { kind: 'try', errorVar: 'err', hasElse: true }, 'Try / Catch'),
				named: false
			})
		).toBe('If it fails');
		expect(
			cardName(node('try-1', 'Try', { kind: 'try', errorVar: 'err', hasElse: true }, 'try-1'))
		).toBe('If it fails');
	});

	it('writes settings lines without code', () => {
		const log = (message: string) =>
			node('l', 'Log', { kind: 'log', level: 'info', message, breakpoint: false });
		expect(cardSettings(log('"Order received"'))).toBe('Info · Order received');
		expect(cardSettings(log('(str "SKU " (:sku data))'))).toBe('Info · Writes to the log');
		expect(
			cardSettings(
				node('w', 'WaitForSignal', {
					kind: 'waitForSignal',
					timeoutMs: '60000',
					responseSchema: { approved: { type: 'boolean' } },
					breakpoint: false
				})
			)
		).toBe('Waits for approved · up to 1 minute');
		expect(
			cardSettings(node('d', 'Delay', { kind: 'delay', durationMs: '300000', breakpoint: false }))
		).toBe('Waits 5 minutes');
		expect(
			cardSettings(
				node('e', 'Error', {
					kind: 'error',
					category: 'permanent',
					code: 'FATAL',
					message: '"Fatal thing"',
					breakpoint: false
				})
			)
		).toBe('FATAL · Fatal thing');
		expect(
			cardSettings(
				node('s', 'Split', {
					kind: 'split',
					syntax: 'wfSplit',
					itemVar: 'item',
					collectionExpr: '(:items data)',
					parallelism: '2',
					breakpoint: false
				})
			)
		).toBe('Each item of items · 2 at once');
	});

	it('says what Done returns from the return map, and what Starts takes', () => {
		expect(mapLiteralKeys('{:sku (:sku data)\n :status "ok" "str-key" {:a 1}}')).toEqual([
			'sku',
			'status',
			'str-key'
		]);
		const fin = (returnExpr: string) =>
			node('finish', 'Finish', { kind: 'finish', returnExpr }, 'Output');
		expect(finishReturnsWords(fin('{:sku (:sku data) :status "ok"}'))).toBe('returns sku, status');
		expect(finishReturnsWords(fin('nil'))).toBe('returns nothing');
		expect(finishReturnsWords(fin('nil'), ['total'])).toBe('returns total');
		expect(finishReturnsWords(fin('result'))).toBe('returns a value');
		expect(slotReturnWords('{:orderId (:orderId f) :notified false :reason "none"}')).toBe(
			'returns orderId, notified, reason'
		);
		expect(slotReturnWords('nil')).toBe('returns nothing');
		expect(slotReturnWords('42')).toBe('returns 42');
		expect(slotReturnWords('(assoc x :ok true)')).toBe('returns a value');
		expect(startsWithWords(['sku', 'qty'])).toBe('with sku, qty');
		expect(startsWithWords([])).toBe('');
	});
});

describe('data-flow arcs', () => {
	it('stay left of both cards (notes sit on the right) and label the field', () => {
		const arc = dataFlowArc(100, 20, 100, 400, 0);
		expect(arc.labelX).toBeLessThan(100);
		expect(arc.path).toMatch(/^M 100 20 C 60 20, 60 400, 100 400$/);
		expect(dataFlowFieldWords({ binding: 'data', paths: [['sku']] })).toBe('sku');
		expect(dataFlowFieldWords({ binding: 'order-total' })).toBe('order-total');
	});
});

describe('card names for code-only bindings (SYN-975)', () => {
	it('names an app step bound to res by its action, a wait bound to sig by its kind', () => {
		const agent = node('res', 'Agent', {
			kind: 'agent',
			agentId: 'http',
			capabilityId: 'http-request'
		} as FlowNodeDetail);
		expect(cardName(agent)).toBe('HTTP request');
		expect(
			cardName(node('sig', 'WaitForSignal', { kind: 'waitForSignal' } as FlowNodeDetail))
		).toBe('Wait for a signal');
		expect(cardName(node('delay-1', 'Delay', { kind: 'delay' } as FlowNodeDetail))).toBe(
			'Wait for a while'
		);
	});

	it("uses the catalog's names for the action and its app once they are loaded", () => {
		catalog.capabilities.set('openai/chat-completion', { displayName: 'Chat with a model' });
		catalog.agents.set('openai', 'OpenAI');
		const step = node('res', 'Agent', {
			kind: 'agent',
			agentId: 'openai',
			capabilityId: 'chat-completion'
		} as FlowNodeDetail);
		expect(cardName(step)).toBe('Chat with a model');
		expect(cardSettings(step)).toBe('OpenAI · Chat with a model');
		catalog.capabilities.clear();
		catalog.agents.clear();
	});

	it('keeps a name the author chose, and the name of a plain value', () => {
		expect(
			cardName(
				node('fetch-order', 'Agent', {
					kind: 'agent',
					agentId: 'http',
					capabilityId: 'http-request'
				} as FlowNodeDetail)
			)
		).toBe('Fetch order');
		expect(cardName(node('x', 'Binding', { kind: 'binding' } as FlowNodeDetail))).toBe('X');
	});
});

describe('clearOfPills (SYN-975)', () => {
	const box = (left: number, top: number, w = 40, h = 16) => ({
		left,
		top,
		right: left + w,
		bottom: top + h
	});

	it('leaves a label alone when it covers no pill', () => {
		expect(clearOfPills(box(0, 0), [box(100, 0)])).toBe(0);
	});

	it('moves a label just below the pill it sits on, and past the next one if that is in the way', () => {
		expect(clearOfPills(box(0, 10), [box(10, 0)])).toBe(10);
		expect(clearOfPills(box(0, 10), [box(10, 0), box(10, 22)])).toBe(32);
	});
});
