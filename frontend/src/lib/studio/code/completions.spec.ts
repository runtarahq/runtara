import { CompletionContext } from '@codemirror/autocomplete';
import { EditorState } from '@codemirror/state';
import { describe, expect, it, vi } from 'vitest';
import type { AgentInfo } from '#lib/api/types.js';
import {
	agentCapabilitiesPage,
	findAgent,
	searchCapabilities
} from '../test-helpers/catalog-fixture';
import type { FlowGraphView, ScopeInfo } from '../types';
import {
	appCompletions,
	buildClojureCompletionSource,
	collectClojureCompletions,
	collectScopedEnumCompletions,
	collectScopedFieldCompletions,
	inCommentOrString,
	type CapabilityLookup
} from './completions';

describe('inCommentOrString', () => {
	it('tells prose (comments, strings) from code', () => {
		expect(inCommentOrString('  ;; reorder low st')).toBe(true);
		expect(inCommentOrString('(wf/log :info "Reorder ')).toBe(true);
		expect(inCommentOrString('(wf/log :info "a;b" (str')).toBe(false);
		expect(inCommentOrString('(let [x (ma')).toBe(false);
		expect(inCommentOrString('(str "a \\" b" (co')).toBe(false);
	});
});

function agent(id: string, name: string, caps: string[]): AgentInfo {
	return {
		id,
		name,
		description: '',
		hasSideEffects: true,
		supportsConnections: false,
		integrationIds: [],
		capabilities: caps.map((c) => ({
			id: c,
			name: c,
			inputType: 'In',
			inputs: [],
			output: { type: 'object' },
			hasSideEffects: true,
			isIdempotent: false,
			rateLimited: false,
			trusted: true
		}))
	};
}

const CATALOG = [
	agent('http', 'HTTP', ['http-request']),
	agent('xero', 'Xero', [
		'create-invoice',
		'get-invoice',
		'list-invoices',
		'void-invoice',
		'email-invoice',
		'pay-invoice'
	])
];

function lookup(perAgent = 5): CapabilityLookup & {
	search: ReturnType<typeof vi.fn>;
	agentCapabilities: ReturnType<typeof vi.fn>;
} {
	return {
		search: vi.fn((q: string) => Promise.resolve(searchCapabilities(CATALOG, { q, perAgent }))),
		agentCapabilities: vi.fn((id: string, q: string) => {
			const found = findAgent(CATALOG, id);
			return found
				? Promise.resolve(agentCapabilitiesPage(found, { q }))
				: Promise.reject(new Error('no such agent'));
		})
	};
}

const GRAPH = {
	config: { requires: [{ namespace: 'http', alias: 'h', kind: 'agent' }] },
	nodes: []
} as unknown as FlowGraphView;

describe('app completions from the agent catalog', () => {
	it('searches for a word, a few actions per app, and offers more of an app', async () => {
		const from = lookup(2);
		const options = await appCompletions('invoice', GRAPH, from);
		expect(from.search).toHaveBeenCalledWith('invoice');
		expect(options.map((o) => o.label)).toEqual([
			'xero/create-invoice',
			'xero/email-invoice',
			'xero/'
		]);
		expect(options[2].displayLabel).toBe('More from Xero…');
	});

	it("lists an app's actions after its alias and the slash, matching what follows", async () => {
		const from = lookup();
		const options = await appCompletions('h/req', GRAPH, from);
		// The workflow calls http by its alias h: the list is http's, the labels use h.
		expect(from.agentCapabilities).toHaveBeenCalledWith('http', 'req');
		expect(options.map((o) => o.label)).toEqual(['h/http-request']);
		expect(await appCompletions('xero/pay', GRAPH, from)).toMatchObject([
			{ label: 'xero/pay-invoice' }
		]);
	});

	it("asks nothing for the language's own namespaces, keywords or one letter", async () => {
		const from = lookup();
		expect(await appCompletions('wf/lo', GRAPH, from)).toEqual([]);
		expect(await appCompletions(':ke', GRAPH, from)).toEqual([]);
		expect(await appCompletions('x', GRAPH, from)).toEqual([]);
		expect(from.search).not.toHaveBeenCalled();
		expect(from.agentCapabilities).not.toHaveBeenCalled();
	});

	it('waits for the typing to pause, and drops an answer a newer key replaced', async () => {
		const from = lookup();
		const source = buildClojureCompletionSource(() => ({ flowGraph: GRAPH }), from, 20);
		const doc = '(let [r (invo';
		const state = EditorState.create({ doc });
		const stale = new CompletionContext(state, doc.length, false);
		const pending = source(stale);
		// A newer key aborts it before the pause is over: nothing is asked for it.
		Object.defineProperty(stale, 'aborted', { value: true });
		expect(await pending).toBeNull();
		expect(from.search).not.toHaveBeenCalled();

		const res = await source(new CompletionContext(state, doc.length, false));
		expect(from.search).toHaveBeenCalledTimes(1);
		expect(res?.options.map((o) => o.label)).toContain('xero/create-invoice');
		// The language's words are offered with them.
		expect(res?.options.map((o) => o.label)).toContain('wf/log');
	});
});

describe('scope-aware field, enum, and purity completions', () => {
	const SCOPE: ScopeInfo = {
		found: true,
		inLoop: true,
		mustBePure: true,
		bindings: [
			{
				name: 'order',
				origin: 'step-output',
				type: {
					type: 'object',
					fields: {
						status: { type: 'string', enumValues: ['paid', 'pending'] },
						customer: {
							type: 'object',
							fields: { id: { type: 'string' }, email: { type: 'string' } }
						}
					}
				}
			}
		],
		variables: { apiKey: { type: 'string' } },
		helpers: [{ name: 'fmt', arity: 1 }]
	};

	it('suggests exact nested fields for get and get-in and suppresses effects in pure scope', () => {
		const opts = collectClojureCompletions({ flowGraph: GRAPH, scope: SCOPE });
		expect(opts.some((o) => o.label === 'order' && o.detail?.includes(':status'))).toBe(true);
		expect(opts.some((o) => o.label === 'wf/log')).toBe(false);

		const getFields = collectScopedFieldCompletions('(get order :', ')', SCOPE);
		expect(getFields.map((c) => c.label)).toEqual([':status', ':customer']);

		const nestedFields = collectScopedFieldCompletions('(get-in order [:customer :', '])', SCOPE);
		expect(nestedFields.map((c) => c.label)).toEqual([':id', ':email']);
	});

	it('suggests allowed enum string values inside equality comparisons', () => {
		const enums = collectScopedEnumCompletions('(= (:status order) "p', SCOPE);
		expect(enums.map((c) => c.label)).toEqual(['paid', 'pending']);
	});

	it('includes wf/now, wf/rand*, str/chars, and branch forms, filtering wf/* in pure scope', () => {
		const impureLabels = collectClojureCompletions({ flowGraph: GRAPH }).map((c) => c.label);
		for (const expected of [
			'wf/now',
			'wf/rand',
			'wf/rand-int',
			'wf/random-uuid',
			'str/chars',
			'when',
			'when-not',
			'if-not',
			'if-let',
			'when-let'
		]) {
			expect(impureLabels).toContain(expected);
		}

		const pureLabels = collectClojureCompletions({ flowGraph: GRAPH, scope: SCOPE }).map(
			(c) => c.label
		);
		expect(pureLabels).not.toContain('wf/now');
		expect(pureLabels).not.toContain('wf/rand');
		expect(pureLabels).not.toContain('wf/rand-int');
		expect(pureLabels).not.toContain('wf/random-uuid');
		for (const pureExpected of ['str/chars', 'when', 'when-not', 'if-not', 'if-let', 'when-let']) {
			expect(pureLabels).toContain(pureExpected);
		}
	});
});
