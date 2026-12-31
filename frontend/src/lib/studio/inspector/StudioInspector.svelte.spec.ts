import '../../../routes/layout.css';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import { core } from '#lib/api/client.js';
import type { RunStep } from '#lib/api/types.js';
import { session } from '#lib/app/session.svelte.js';
import type { FlowGraphView, FlowNode, UiEdit } from '../types';
import { ensureWasmLoaded, projectLispFlowGraph, setAgentCatalog } from '../wasm';
import StudioInspector from './StudioInspector.svelte';

const SOURCE = `(ns spec.panel-words
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "Panel Words"
   :inputs {:sku {:type :string :required true}}})

(defn run [data]
  (let [_ ^{:id "log-stock-check"} (wf/log :info "Checking stock")
        approval ^{:id "inventory-approval"} (wf/wait-for-signal {:timeout-ms 60000
                                      :response-schema {:approved {:type :boolean :required true}}})
        summary ^{:id "summarize"} (http/http-request {:url "https://example.com/summary"})]
    {:approved (:approved approval) :summary summary}))
`;

/** Words of the DSL that must not show anywhere in the panel. */
const DSL_WORDS = [
	'Apply',
	'Timeout (ms)',
	'(ms)',
	'On-wait',
	'signal var',
	'Action correlation',
	'Ctx param',
	'Data param',
	'Rate budget',
	'Namespace',
	':INPUTS',
	':inputs',
	'WaitForSignal',
	'#inventory-approval',
	'Test step in REPL',
	'Breakpoint',
	'Step ID',
	'Durable'
];

let flowGraph: FlowGraphView;

function nodeById(id: string): FlowNode {
	const n = flowGraph.nodes.find((x) => x.id === id);
	if (!n) throw new Error(`no node ${id}`);
	return n;
}

function runStep(partial: Partial<RunStep>): RunStep {
	return {
		stepId: 'inventory-approval',
		number: 3,
		stepName: 'inventory-approval',
		stepType: 'WaitForSignal',
		kindLabel: 'Wait',
		named: true,
		status: 'completed',
		startedAt: null,
		durationMs: 1200,
		inputs: {},
		outputs: null,
		error: null,
		connection: null,
		attempts: [],
		...partial
	};
}

async function mount(
	nodeId: string,
	extra: Partial<{
		runSteps: Record<string, RunStep>;
		onApplyEdit: (edit: UiEdit) => Promise<boolean>;
		onTestStepInRepl: (id: string) => void;
	}> = {}
) {
	const onApplyEdit = vi.fn(extra.onApplyEdit ?? (() => Promise.resolve(true)));
	const screen = await render(StudioInspector, {
		flowGraph,
		lispSource: SOURCE,
		selectedNode: nodeById(nodeId),
		onApplyEdit,
		onSelectNode: () => {},
		runSteps: extra.runSteps ?? null,
		onTestStepInRepl: extra.onTestStepInRepl
	});
	screen.container.style.width = '400px';
	return { screen, onApplyEdit };
}

/** Opens every closed section, so hidden settings are checked too. */
async function openAllSections() {
	for (const title of ['If it fails', 'More']) {
		const btn = page.getByRole('button', { name: new RegExp(`^.?\\s*${title}`) });
		const el = btn.query() as HTMLButtonElement | null;
		if (el && el.getAttribute('aria-expanded') === 'false') await userEvent.click(btn);
	}
}

function panelText(): string {
	const el = document.querySelector('[data-testid="studio-inspector"]') as HTMLElement;
	const values = [...el.querySelectorAll('input, textarea, select')]
		.map((f) => (f as HTMLInputElement).value)
		.join(' ');
	return `${el.textContent ?? ''} ${values}`;
}

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

describe('StudioInspector.svelte (Chromium browser)', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
		const projected = await projectLispFlowGraph(SOURCE);
		if (!projected.success) throw new Error('projection failed');
		flowGraph = projected.flowGraph;
	});

	it('heads every panel with the step name and its kind in words, in the fixed section order', async () => {
		const { screen } = await mount('inventory-approval');
		const heading = page.getByTestId('inspector-heading');
		await expect.element(heading).toMatchTextContent(/Inventory approval/);
		await expect.element(heading).toMatchTextContent(/Wait for a signal/);
		expect(heading.element().textContent).not.toContain('WaitForSignal');
		expect(heading.element().textContent).not.toContain('#');

		const order = [...screen.container.querySelectorAll('[data-panel-section]')].map((s) =>
			s.getAttribute('data-panel-section')
		);
		const fixed = [
			'What it does',
			'What it uses',
			'Values in',
			'What it returns',
			'Next',
			'If it fails',
			'More'
		];
		const positions = order.map((t) => fixed.indexOf(t ?? '')).filter((i) => i >= 0);
		expect(positions).toEqual([...positions].sort((a, b) => a - b));
		expect(order).toContain('What it does');
		expect(order).toContain('What it returns');
		expect(order).toContain('More');
	});

	it('shows no DSL words for a wait step, an agent step or the workflow settings', async () => {
		for (const id of ['inventory-approval', 'summarize', 'start']) {
			const { screen } = await mount(id);
			await openAllSections();
			const text = panelText();
			for (const word of DSL_WORDS) {
				expect(text, `${id} shows "${word}"`).not.toContain(word);
			}
			await screen.unmount();
		}
		const { screen } = await mount('summarize');
		expect(screen.container.querySelector('button[type="submit"]')).toBeNull();
	});

	it('shows a time limit in human units and writes it back in milliseconds', async () => {
		const { onApplyEdit } = await mount('inventory-approval');
		const amount = page.getByLabelText(/^Time limit$/);
		await expect.element(amount).toHaveValue('1');
		await expect.element(page.getByLabelText(/^Time limit unit$/)).toHaveValue('minutes');

		await userEvent.fill(amount, '2');
		await userEvent.tab();
		await expect.poll(() => onApplyEdit.mock.calls.length).toBe(1);
		expect(onApplyEdit.mock.calls[0][0]).toEqual({
			op: 'updateStepConfig',
			nodeId: 'inventory-approval',
			timeoutMs: '120000'
		});

		await userEvent.selectOptions(page.getByLabelText(/^Time limit unit$/), 'hours');
		await expect.poll(() => onApplyEdit.mock.calls.length).toBe(2);
		expect(onApplyEdit.mock.calls[1][0]).toEqual({
			op: 'updateStepConfig',
			nodeId: 'inventory-approval',
			timeoutMs: '7200000'
		});
	});

	it('applies text on blur and after a pause in typing, with the same UiEdit', async () => {
		const { onApplyEdit } = await mount('log-stock-check');
		const message = page.getByLabelText(/^Message$/);
		await expect.element(message).toHaveValue('Checking stock');

		await userEvent.fill(message, 'Stock checked');
		await userEvent.tab();
		await expect.poll(() => onApplyEdit.mock.calls.length).toBe(1);
		expect(onApplyEdit.mock.calls[0][0]).toEqual({
			op: 'updateStepConfig',
			nodeId: 'log-stock-check',
			message: '"Stock checked"'
		});

		await userEvent.type(message, '!');
		expect(onApplyEdit).toHaveBeenCalledTimes(1);
		await expect.poll(() => onApplyEdit.mock.calls.length, { timeout: 2000 }).toBe(2);
		expect(onApplyEdit.mock.calls[1][0]).toEqual({
			op: 'updateStepConfig',
			nodeId: 'log-stock-check',
			message: '"Stock checked!"'
		});
	});

	it('applies a choice and the pause switch on change', async () => {
		const { onApplyEdit } = await mount('log-stock-check');
		await userEvent.selectOptions(page.getByLabelText(/^Kind of entry$/), 'Warning');
		await expect.poll(() => onApplyEdit.mock.calls.length).toBe(1);
		expect(onApplyEdit.mock.calls[0][0]).toEqual({
			op: 'updateStepConfig',
			nodeId: 'log-stock-check',
			logLevel: 'warning'
		});

		await userEvent.click(page.getByRole('button', { name: /More/ }));
		await userEvent.click(page.getByRole('switch', { name: 'Pause here when debugging' }));
		await expect.poll(() => onApplyEdit.mock.calls.length).toBe(2);
		expect(onApplyEdit.mock.calls[1][0]).toMatchObject({
			op: 'updateStepConfig',
			nodeId: 'log-stock-check',
			breakpoint: true
		});
	});

	it('does not apply on mount, on switching steps, or for an unchanged value', async () => {
		const { screen, onApplyEdit } = await mount('log-stock-check');
		const message = page.getByLabelText(/^Message$/);
		await expect.element(message).toHaveValue('Checking stock');

		// Focus and leave without a change; type the same text back.
		await userEvent.click(message);
		await userEvent.tab();
		await userEvent.fill(message, 'Checking stock');
		await userEvent.tab();

		// Type, then another step is selected before the pause ends.
		await userEvent.type(message, ' later');
		await screen.rerender({
			flowGraph,
			lispSource: SOURCE,
			selectedNode: nodeById('inventory-approval'),
			onApplyEdit,
			onSelectNode: () => {}
		});
		await expect.element(page.getByTestId('inspector-heading')).toMatchTextContent(/Inventory/);
		await screen.rerender({
			flowGraph,
			lispSource: SOURCE,
			selectedNode: nodeById('summarize'),
			onApplyEdit,
			onSelectNode: () => {}
		});
		await sleep(900);
		expect(onApplyEdit).not.toHaveBeenCalled();
	});

	it('lists what later steps can use, with the run value or none recorded yet', async () => {
		const first = await mount('inventory-approval');
		const outputs = page.getByTestId('inspector-later-steps');
		await expect.element(outputs).toMatchTextContent(/Inventory approval › approved/);
		await expect.element(outputs).toMatchTextContent(/no value recorded yet/);
		await first.screen.unmount();

		const approval = nodeById('inventory-approval');
		const key = approval.runtimeStepId ?? approval.id;
		await mount('inventory-approval', {
			runSteps: { [key]: runStep({ outputs: { approved: true } }) }
		});
		await expect.element(outputs).toMatchTextContent(/Inventory approval › approved/);
		await expect
			.element(page.getByTestId('inspector-output').first())
			.toMatchTextContent(/approved\s*yes/);
		await expect.element(page.getByTestId('inspector-run-line')).toMatchTextContent(/Finished/);
	});

	it('offers "Try this step" as a quiet action in More', async () => {
		const onTestStepInRepl = vi.fn();
		await mount('log-stock-check', { onTestStepInRepl });
		expect(document.querySelector('[data-testid="inspector-try-step"]')).toBeNull();
		await userEvent.click(page.getByRole('button', { name: /More/ }));
		await userEvent.click(page.getByTestId('inspector-try-step'));
		expect(onTestStepInRepl).toHaveBeenCalledWith('log-stock-check');
	});

	it('writes a note as it is typed, on blur, without a Save button', async () => {
		const { onApplyEdit } = await mount('log-stock-check');
		const editor = page.getByTestId('studio-note-editor');
		expect(editor.getByRole('button', { name: /Save note|Add note/ }).elements()).toHaveLength(0);
		await userEvent.fill(editor.getByRole('textbox'), 'Logs before the approval');
		await userEvent.tab();
		await expect.poll(() => onApplyEdit.mock.calls.length).toBe(1);
		expect(onApplyEdit.mock.calls[0][0]).toEqual({
			op: 'setNote',
			nodeId: 'log-stock-check',
			text: 'Logs before the approval'
		});
	});

	it('shows pure path return values on Try and hides durable controls on pure visual Split', async () => {
		const span = { start: 0, end: 0, startLine: 1, startCol: 1, endLine: 1, endCol: 1 };
		const tryNode: FlowNode = {
			id: 'try-1',
			named: false,
			kind: 'Try',
			label: 'try-1',
			span,
			slotReturns: {
				'catch:else': {
					exprSource: '{:notified false :reason "no-conversation"}',
					span
				}
			},
			detail: { kind: 'try', errorVar: 'err', hasElse: true }
		};
		const pureSplitNode: FlowNode = {
			id: 'results',
			named: true,
			kind: 'Split',
			label: 'results',
			span,
			detail: {
				kind: 'split',
				syntax: 'mapv',
				itemVar: 'doc',
				collectionExpr: 'docs',
				breakpoint: false
			}
		};
		const syntheticGraph: FlowGraphView = {
			workflowName: 'test',
			config: { rateLimitBudgetMs: 0 },
			nodes: [tryNode, pureSplitNode],
			edges: []
		};

		const first = await render(StudioInspector, {
			props: {
				flowGraph: syntheticGraph,
				lispSource: SOURCE,
				selectedNode: tryNode,
				onApplyEdit: () => Promise.resolve(true),
				onSelectNode: () => {}
			}
		});
		const returns = page.getByTestId('inspector-slot-returns');
		await expect.element(returns).toBeVisible();
		await expect.element(returns).toMatchTextContent(/If it fails/);
		await expect.element(returns).toMatchTextContent(/returns notified, reason/);
		await expect.element(returns).toMatchTextContent(/no-conversation/);
		await first.unmount();

		await render(StudioInspector, {
			props: {
				flowGraph: syntheticGraph,
				lispSource: SOURCE,
				selectedNode: pureSplitNode,
				onApplyEdit: () => Promise.resolve(true),
				onSelectNode: () => {}
			}
		});
		expect(document.querySelector('#split-par')).toBeNull();
		expect(document.querySelector('#ctrl-durable')).toBeNull();
		expect(document.querySelector('#ctrl-step-id')).toBeNull();
		expect(document.querySelector('#split-collection')).not.toBeNull();
	});

	it('marks empty required app-step inputs inline as required and clears when filled (SYN-976)', async () => {
		await setAgentCatalog([
			{
				id: 'http',
				name: 'HTTP',
				description: 'HTTP requests',
				hasSideEffects: true,
				supportsConnections: true,
				integrationIds: [],
				capabilities: [
					{
						id: 'http-request',
						name: 'HTTP Request',
						description: 'Send an HTTP request',
						inputType: 'object',
						inputs: [
							{
								name: 'url',
								displayName: 'URL',
								type: 'string',
								required: true,
								description: 'Full URL to send the request to'
							}
						],
						output: { type: 'object' },
						hasSideEffects: true,
						isIdempotent: false,
						rateLimited: false
					}
				]
			}
		]);
		const { screen } = await mount('summarize');
		const urlInput = page.getByLabelText(/URL/i);
		await expect.element(urlInput).toBeVisible();
		await userEvent.clear(urlInput);
		await expect.element(page.getByTestId('cap-input-required-url')).toHaveTextContent('Required');
		expect(urlInput.element().getAttribute('aria-invalid')).toBe('true');

		await userEvent.type(urlInput, 'https://httpbin.org/get');
		await expect
			.poll(() => document.querySelector('[data-testid="cap-input-required-url"]'))
			.toBeNull();
		expect(urlInput.element().getAttribute('aria-invalid')).toBeNull();
		await screen.unmount();
	});

	it('opens TestCapabilityDialog from "Test this step…" with pre-populated step inputs (F13)', async () => {
		session.me = {
			org_id: 'org_1',
			user_id: 'u1',
			email: 'u1@example.com',
			name: 'Local User',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
		const testCapSpy = vi.spyOn(core, 'testCapability').mockResolvedValue({
			success: true,
			executionTimeMs: 35,
			engine: 'executor',
			output: { status: 200, body: { ok: true } }
		});

		const { screen } = await mount('summarize');
		await expect.element(screen.getByTestId('agent-test-step-btn')).toBeVisible();
		await screen.getByTestId('agent-test-step-btn').click();

		await expect.element(screen.getByTestId('test-capability-dialog')).toBeVisible();
		await expect
			.element(screen.getByTestId('test-cap-input-url'))
			.toHaveValue('https://example.com/summary');

		await screen.getByTestId('test-capability-run').click();
		await expect.element(screen.getByTestId('test-capability-result')).toBeVisible();
		expect(testCapSpy).toHaveBeenCalledWith('http', 'http-request', {
			connectionId: null,
			input: { url: 'https://example.com/summary' }
		});

		await screen.unmount();
	});
});
