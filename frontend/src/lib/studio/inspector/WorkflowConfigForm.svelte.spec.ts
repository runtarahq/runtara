import '../../../routes/layout.css';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { FlowGraphView, FlowNode, UiEdit } from '../types';
import { ensureWasmLoaded, projectLispFlowGraph } from '../wasm';
import WorkflowConfigForm from './WorkflowConfigForm.svelte';

const RECORDS = `(ns spec.records
  (:require [runtara.core :as wf]))

(def config
  {:name "Order lifecycle"
   :label-concurrency :queue
   :carry-state-forward true
   :keep-latest-per-label true
   :state {:stage {:type :string :label "Stage"}
           :customer {:type :object :properties {:name {:type :string} :country {:type :string}}}
           :tags {:type :array :items {:type :string}}
           :lineItems {:type :array :items {:type :object :properties {:sku {:type :string}}}}}})

(defn run [data]
  {:ok true})
`;

const PLAIN = `(ns spec.plain
  (:require [runtara.core :as wf]))

(def config
  {:name "Plain"})

(defn run [data]
  {:ok true})
`;

async function graph(source: string): Promise<FlowGraphView> {
	const res = await projectLispFlowGraph(source);
	if (!res.success) throw new Error(res.error);
	return res.flowGraph;
}

function startNode(g: FlowGraphView): FlowNode {
	const n = g.nodes.find((x) => x.detail.kind === 'start');
	if (!n) throw new Error('no start node');
	return n;
}

describe('Workflow settings › Records (spec 16)', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
	});

	it('shows the four choices as cards with the chosen one marked, the switches and the publish note', async () => {
		const g = await graph(RECORDS);
		const onApplyEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
		const screen = await render(WorkflowConfigForm, {
			node: startNode(g),
			flowGraph: g,
			onApplyEdit
		});
		const section = screen.getByTestId('inspector-records');
		await expect.element(section).toBeVisible();
		await expect
			.element(screen.getByTestId('records-publish-note'))
			.toHaveTextContent('Changes apply when you publish.');

		const cards = screen.container.querySelectorAll('[data-choice]');
		expect([...cards].map((c) => c.getAttribute('data-choice'))).toEqual([
			'allow',
			'queue',
			'refuse',
			'once'
		]);
		const picked = screen.container.querySelector('[data-picked="true"]')!;
		expect(picked.getAttribute('data-choice')).toBe('queue');
		expect(picked.textContent).toContain('Wait in line');
		expect(picked.textContent).toContain(
			'The new run waits until the one in progress ends, then starts, in the order they came.'
		);
		expect(picked.textContent).toContain('Typical: Records that runs change');

		await expect
			.element(screen.getByRole('switch', { name: "Start each run with the label's latest data" }))
			.toHaveAttribute('aria-checked', 'true');
		await expect
			.element(screen.getByRole('switch', { name: 'Every run needs a label' }))
			.toHaveAttribute('aria-checked', 'false');
		expect(section.element().textContent).toContain(
			'A start without a label is turned away, so no run is left outside the records.'
		);
	});

	it('applies a choice and a switch as edits to the draft, a default removing the setting', async () => {
		const g = await graph(RECORDS);
		const onApplyEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
		const screen = await render(WorkflowConfigForm, {
			node: startNode(g),
			flowGraph: g,
			onApplyEdit
		});
		await screen.getByText('Only once').click();
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toEqual({ op: 'updateWorkflowConfig', labelConcurrency: 'once' });

		await screen.getByRole('switch', { name: 'Every run needs a label' }).click();
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toMatchObject({ op: 'updateWorkflowConfig', labelRequired: true });

		await screen.getByRole('switch', { name: "Keep each label's latest run" }).click();
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toMatchObject({ keepLatestPerLabel: null });

		await screen.getByText('Run anyway').click();
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toMatchObject({ labelConcurrency: null });
	});

	it('lists the columns of the Records table by label and how each shows, without paths or types', async () => {
		const g = await graph(RECORDS);
		const screen = await render(WorkflowConfigForm, {
			node: startNode(g),
			flowGraph: g,
			onApplyEdit: () => Promise.resolve(true)
		});
		const cols = screen.getByTestId('record-columns');
		const row = (name: string) =>
			screen.container.querySelector(`[data-column="${name}"]`)?.textContent?.replace(/\s+/g, ' ');
		expect(row('stage')).toContain('Stage');
		expect(row('stage')).toContain('its own column');
		expect(row('customer')).toContain('2 columns, one for each of its fields');
		expect(row('tags')).toContain('one cell, as chips');
		expect(row('lineItems')).toContain('Line items');
		expect(row('lineItems')).toContain('one cell, a count; opens the list');
		const text = cols.element().textContent ?? '';
		for (const word of ['state.', 'array', 'string', 'object', 'lineItems']) {
			expect(text).not.toContain(word);
		}
	});

	it('stays closed with one line on a workflow that does not use records', async () => {
		const g = await graph(PLAIN);
		const screen = await render(WorkflowConfigForm, {
			node: startNode(g),
			flowGraph: g,
			onApplyEdit: () => Promise.resolve(true)
		});
		const section = screen.getByTestId('inspector-records');
		expect(section.element().textContent).toContain('Run anyway');
		expect(screen.container.querySelector('[data-choice]')).toBeNull();
		await screen.getByRole('button', { name: /Records/ }).click();
		expect(screen.container.querySelectorAll('[data-choice]').length).toBe(4);
		expect(screen.getByTestId('record-columns').element().textContent).toContain(
			"This workflow hasn't said which fields its runs save"
		);
	});
});

describe('Workflow settings › how long a run may live & memoryMb (R3-4, R3-6)', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
	});

	it('says :max-lifetime in words when set, emits updateWorkflowConfig edits and clear-to-null (R3-6)', async () => {
		const lived = await graph(
			PLAIN.replace('{:name "Plain"}', '{:name "Plain" :max-lifetime "30d"}')
		);
		const onApplyEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
		const screen = await render(WorkflowConfigForm, {
			node: startNode(lived),
			flowGraph: lived,
			onApplyEdit
		});
		const line = screen.getByTestId('wf-max-lifetime');
		await expect.element(line).toBeVisible();
		await expect
			.element(screen.getByTestId('wf-max-lifetime-words'))
			.toHaveTextContent('30 days, waits included');
		await expect.element(screen.getByTestId('wf-max-lifetime-input')).toHaveValue('30d');

		// Edit to 14d
		await screen.getByTestId('wf-max-lifetime-input').fill('14d');
		screen.getByTestId('wf-max-lifetime-input').element().dispatchEvent(new Event('blur'));
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toEqual({ op: 'updateWorkflowConfig', maxLifetime: '14d' });

		// Invalid value shows inline error and does not emit edit
		const callsBeforeInvalid = onApplyEdit.mock.calls.length;
		await screen.getByTestId('wf-max-lifetime-input').fill('soon');
		screen.getByTestId('wf-max-lifetime-input').element().dispatchEvent(new Event('blur'));
		await expect.element(screen.getByTestId('wf-max-lifetime-error')).toBeVisible();
		expect(onApplyEdit.mock.calls.length).toBe(callsBeforeInvalid);

		// Restore and clear to null
		await screen.getByTestId('wf-max-lifetime-input').fill('30d');
		await screen.getByTestId('wf-max-lifetime-clear').click();
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toEqual({ op: 'updateWorkflowConfig', maxLifetime: null });
		await screen.unmount();

		const plain = await graph(PLAIN);
		const onPlainEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
		const plainScreen = await render(WorkflowConfigForm, {
			node: startNode(plain),
			flowGraph: plain,
			onApplyEdit: onPlainEdit
		});
		expect(plainScreen.container.querySelector('[data-testid="wf-max-lifetime-words"]')).toBeNull();
		await plainScreen.getByTestId('wf-max-lifetime-input').fill('7d');
		plainScreen.getByTestId('wf-max-lifetime-input').element().dispatchEvent(new Event('blur'));
		await expect
			.poll(() => onPlainEdit.mock.calls.at(-1)?.[0])
			.toEqual({ op: 'updateWorkflowConfig', maxLifetime: '7d' });
		await plainScreen.unmount();
	});

	it('validates memoryMb against 1..65536 and memoryFloorBytes and invokes onChangeMemoryMb (R3-4)', async () => {
		const plain = await graph(PLAIN);
		const onChangeMemoryMb = vi.fn<(mb: number) => boolean>(() => true);
		const screen = await render(WorkflowConfigForm, {
			node: startNode(plain),
			flowGraph: plain,
			memoryMb: 256,
			memoryFloorBytes: 64 * 1024 * 1024,
			onChangeMemoryMb,
			onApplyEdit: () => Promise.resolve(true)
		});

		await screen.getByTestId('inspector-more').getByRole('button').first().click();
		const memInput = screen.getByTestId('wf-memory-mb');
		await expect.element(memInput).toHaveValue(256);
		await expect
			.element(screen.getByTestId('wf-memory-mb-hint'))
			.toHaveTextContent('Minimum 64 MiB (64 MB floor). Max 65,536 MiB.');

		// Below floor rejects without committing
		await memInput.fill('32');
		memInput.element().dispatchEvent(new Event('blur'));
		await expect
			.element(screen.getByTestId('wf-memory-mb-error'))
			.toMatchTextContent(/Must be at least 64 MiB/);
		expect(onChangeMemoryMb).not.toHaveBeenCalled();

		// Above max rejects without committing
		await memInput.fill('70000');
		memInput.element().dispatchEvent(new Event('blur'));
		await expect
			.element(screen.getByTestId('wf-memory-mb-error'))
			.toMatchTextContent(/1 and 65,536 MiB/);
		expect(onChangeMemoryMb).not.toHaveBeenCalled();

		// Valid value calls onChangeMemoryMb
		await memInput.fill('512');
		memInput.element().dispatchEvent(new Event('blur'));
		await expect.poll(() => onChangeMemoryMb.mock.calls.length).toBe(1);
		expect(onChangeMemoryMb).toHaveBeenCalledWith(512);
		await screen.unmount();
	});
});

describe('Workflow settings › :durable default, rateLimitBudgetMs fallback & :on-upgrade (P1-9, P1-10)', () => {
	beforeAll(async () => {
		await ensureWasmLoaded();
	});

	it('defaults omitted :durable to true and rateLimitBudgetMs fallback to 60_000 (1 minute) (P1-9)', async () => {
		const g = await graph(PLAIN);
		// Simulate an upstream projection where optional config fields are omitted.
		const omittedConfigGraph: FlowGraphView = {
			...g,
			config: {
				...g.config,
				durable: undefined,
				rateLimitBudgetMs: undefined as unknown as number
			}
		};
		const onApplyEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
		const screen = await render(WorkflowConfigForm, {
			node: startNode(omittedConfigGraph),
			flowGraph: omittedConfigGraph,
			onApplyEdit
		});

		await screen.getByTestId('inspector-more').getByRole('button').first().click();

		const durableSwitch = screen.getByRole('switch', {
			name: 'Keep progress if the server restarts'
		});
		await expect.element(durableSwitch).toHaveAttribute('aria-checked', 'true');
		await expect
			.element(screen.getByLabelText('Longest wait when an app is busy'))
			.toHaveValue('1');
		await expect
			.element(screen.getByLabelText('Longest wait when an app is busy unit'))
			.toHaveValue('minutes');

		// Toggling durability off emits { durable: false }
		await durableSwitch.click();
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toEqual({ op: 'updateWorkflowConfig', durable: false });

		await screen.unmount();
	});

	it('syncs :on-upgrade select with config.onUpgrade and emits updates/clears (P1-10)', async () => {
		const withOnUpgrade = await graph(
			PLAIN.replace('{:name "Plain"}', '{:name "Plain" :on-upgrade :run}')
		);
		expect(withOnUpgrade.config.onUpgrade).toBe('run');

		const onApplyEdit = vi.fn<(edit: UiEdit) => Promise<boolean>>(() => Promise.resolve(true));
		const screen = await render(WorkflowConfigForm, {
			node: startNode(withOnUpgrade),
			flowGraph: withOnUpgrade,
			onApplyEdit
		});

		await screen.getByTestId('inspector-more').getByRole('button').first().click();
		const select = screen.getByTestId('wf-on-upgrade');
		await expect.element(select).toHaveValue('run');

		await select.selectOptions('skip');
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toEqual({ op: 'updateWorkflowConfig', onUpgrade: 'skip' });

		await select.selectOptions('');
		await expect
			.poll(() => onApplyEdit.mock.calls.at(-1)?.[0])
			.toEqual({ op: 'updateWorkflowConfig', onUpgrade: null });

		await screen.unmount();
	});
});
