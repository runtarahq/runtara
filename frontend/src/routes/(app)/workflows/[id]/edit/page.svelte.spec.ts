import '../../../../layout.css';
import { EditorView } from '@codemirror/view';
import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core, live as liveApi } from '#lib/api/client.js';
import type {
	Dimension,
	Page,
	RunDetail,
	RunSummary,
	RunStep,
	Space,
	WorkflowDetail,
	WorkflowOverview
} from '#lib/api/types.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import { createLiveClient } from '#lib/live/live.js';
import { installLiveClient } from '#lib/live/use-live.svelte.js';
import { shell } from '#lib/shell/shell.svelte.js';
import { ensureWasmLoaded, setAgentCatalog } from '#lib/studio/wasm.js';
import PageComponent from './+page.svelte';

const mockGoto = vi.fn<(...args: unknown[]) => Promise<void>>().mockResolvedValue(undefined);
const mockPageState = {
	params: { id: 'wf_1' } as Record<string, string>,
	url: new URL('http://localhost/workflows/wf_1/edit')
};

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args),
	beforeNavigate: () => {}
}));

vi.mock('$app/state', () => ({
	page: {
		get params() {
			return mockPageState.params;
		},
		get url() {
			return mockPageState.url;
		}
	}
}));

const SMOKE_SOURCE = `(ns spec.route-smoke
  (:require [runtara.core :as wf]))

(def config
  {:name "Route Smoke"
   :durable true})

(defn run [data]
  (let [_ ^{:id "log-hello"} (wf/log :info "hello")]
    {:ok true}))
`;

const DIMENSIONS: Dimension[] = [
	{
		id: 'dim_fn',
		key: 'function',
		name: 'Function',
		noun: 'function',
		noneLabel: 'No function',
		position: 0
	}
];

const SPACES: Space[] = [
	{
		id: 'sp_top',
		name: 'Acme',
		slug: 'acme',
		parentId: null,
		dimensionId: null,
		path: [],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	},
	{
		id: 'sp_ops',
		name: 'Operations',
		slug: 'operations',
		parentId: 'sp_top',
		dimensionId: 'dim_fn',
		path: [{ id: 'sp_top', name: 'Acme', slug: 'acme' }],
		icon: null,
		createdAt: '2026-01-01T00:00:00Z'
	}
];

function makeWorkflow(over: Partial<WorkflowDetail> = {}): WorkflowDetail {
	return {
		id: 'wf_1',
		name: 'Route Smoke',
		description: 'Smoke test',
		created: '2026-01-01T00:00:00Z',
		updated: '2026-01-01T00:00:00Z',
		currentVersionNumber: 1,
		lastVersionNumber: 1,
		lispSource: SMOKE_SOURCE,
		layoutSidecar: null,
		spaceId: 'sp_ops',
		version: 1,
		...over
	};
}

function runsPage(content: RunSummary[]): Page<RunSummary> {
	return {
		content,
		number: 0,
		size: 20,
		totalElements: content.length,
		totalPages: 1,
		first: true,
		last: true,
		numberOfElements: content.length
	};
}

/** The Studio panel's heading: the selected step's name in words ("log-hello" → "Log hello"). */
function panelHeading(): string {
	return document.querySelector('[data-testid="inspector-heading"] h2')?.textContent ?? '';
}

describe('/workflows/[id]/edit/+page.svelte (Chromium browser)', () => {
	let liveClient: ReturnType<typeof createLiveClient>;

	beforeEach(async () => {
		vi.restoreAllMocks();
		// The editor needs a wide screen; a phone gets the read-only view (tested below).
		await page.viewport(1280, 900);
		mockGoto.mockClear();
		mockPageState.params = { id: 'wf_1' };
		mockPageState.url = new URL('http://localhost/workflows/wf_1/edit');
		await ensureWasmLoaded();
		await setAgentCatalog([]);

		session.me = {
			org_id: 'org_acme',
			user_id: 'u_me',
			email: 'lena@acme.test',
			name: 'Lena',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};

		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: SPACES, dimensions: DIMENSIONS },
			cursor: '1'
		});
		await reloadSpaces();

		// No stored source: the Studio falls back to the detail's lispSource.
		vi.spyOn(core, 'workflowSource').mockRejectedValue(
			new ApiRequestError(404, 'not_found', 'No source')
		);

		vi.spyOn(core, 'runs').mockResolvedValue({ data: runsPage([]), cursor: '1' });

		vi.spyOn(liveApi, 'setTopics').mockResolvedValue({
			data: { topics: [], cursor: '1' },
			cursor: '1'
		});
		liveClient = createLiveClient({ fetch: () => new Promise(() => {}) });
		installLiveClient(liveClient);
		liveClient.manager.handleReady({ clientId: 'c1', cursor: '1', resumed: false, topics: [] });
	});

	afterEach(async () => {
		liveClient.stop();
		await page.viewport(414, 896);
	});

	it('mounts StudioWorkspace, sets TopBar breadcrumb, and pre-selects ?step=', async () => {
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(makeWorkflow());
		mockPageState.url = new URL('http://localhost/workflows/wf_1/edit?step=log-hello');

		const screen = await render(PageComponent);
		await expect.element(screen.getByTestId('studio-workspace')).toBeVisible();
		await expect.element(screen.getByTestId('studio-canvas')).toBeVisible();
		await expect.poll(panelHeading).toBe('Log hello');
		expect(shell.scope?.spaceId).toBe('sp_ops');
		expect(shell.extra.map((c) => c.label)).toContain('Route Smoke');
		await screen.unmount();
	});

	it('pre-selects the wait step a question link names by its action key', async () => {
		const waitSource = `(ns spec.route-wait
  (:require [runtara.core :as wf]))

(def config {:name "Route Wait"})

(defn run [data]
  (let [answer (wf/wait-for-signal
                 {:timeout-ms 60000
                  :response-schema {:decision {:type :string :required true}}
                  :action {:key "credit_limit_increase"}})]
    answer))
`;
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(makeWorkflow({ lispSource: waitSource }));
		mockPageState.url = new URL('http://localhost/workflows/wf_1/edit?step=credit_limit_increase');
		const screen = await render(PageComponent);
		await expect.element(screen.getByTestId('studio-canvas')).toBeVisible();
		// Named as its card names it: `answer` is only a code name, so by what it does (SYN-975).
		await expect.poll(panelHeading).toBe('Wait for a signal');
		await screen.unmount();
	});

	it('scopes the breadcrumb from the overview when the detail carries no spaceId', async () => {
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(makeWorkflow({ spaceId: undefined }));
		const overviewSpy = vi.spyOn(core, 'workflowOverview').mockResolvedValue({
			data: { workflow: { spaceId: 'sp_ops' } } as WorkflowOverview,
			cursor: '1'
		});

		const screen = await render(PageComponent);
		await expect.element(screen.getByTestId('studio-workspace')).toBeVisible();
		await expect.poll(() => shell.scope?.spaceId).toBe('sp_ops');
		expect(overviewSpy).toHaveBeenCalledWith('wf_1');
		expect(shell.extra.map((c) => c.label)).toContain('Route Smoke');
		await screen.unmount();
	});

	it('does not ask the overview when the detail already has the space', async () => {
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(makeWorkflow());
		const overviewSpy = vi.spyOn(core, 'workflowOverview');

		const screen = await render(PageComponent);
		await expect.element(screen.getByTestId('studio-workspace')).toBeVisible();
		expect(shell.scope?.spaceId).toBe('sp_ops');
		expect(overviewSpy).not.toHaveBeenCalled();
		await screen.unmount();
	});

	it('allows selecting another node after ?step= pre-selection without locking', async () => {
		const twoStepSource = `(ns spec.route-two-steps
  (:require [runtara.core :as wf]))

(def config
  {:name "Two Step"
   :durable true})

(defn run [data]
  (let [_ ^{:id "step-a"} (wf/log :info "first")
        _ ^{:id "step-b"} (wf/log :info "second")]
    {:ok true}))
`;
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(
			makeWorkflow({ lispSource: twoStepSource, name: 'Two Step' })
		);
		mockPageState.url = new URL('http://localhost/workflows/wf_1/edit?step=step-a');

		const screen = await render(PageComponent);
		await expect.element(screen.getByTestId('studio-workspace')).toBeVisible();
		await expect.poll(panelHeading).toBe('Step a');

		const stepBNode = screen.container.querySelector('[data-node-id="step-b"]');
		expect(stepBNode).not.toBeNull();
		await userEvent.click(stepBNode as HTMLElement);

		await expect.poll(panelHeading).toBe('Step b');
		await userEvent.keyboard('{Escape}');
		await expect.poll(panelHeading).not.toBe('Step a');
		await screen.unmount();
	});

	it('Cmd/Ctrl+S saves the draft now, pinning the live version first', async () => {
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(makeWorkflow());
		const pinSpy = vi.spyOn(core, 'setCurrentVersion').mockResolvedValue(undefined);
		const saveSpy = vi.spyOn(core, 'saveWorkflowSource').mockResolvedValue({
			version: 2,
			createdVersion: true,
			checksum: 'sum-2',
			warnings: [],
			saved: true
		});
		const screen = await render(PageComponent);
		await expect.element(screen.getByTestId('studio-workspace')).toBeVisible();
		await expect
			.poll(() => screen.getByTestId('studio-state').element().textContent ?? '')
			.toContain('Live');

		// Nothing to save yet: the shortcut does nothing.
		await userEvent.keyboard('{Control>}s{/Control}');
		expect(saveSpy).not.toHaveBeenCalled();

		await userEvent.click(page.getByRole('button', { name: 'More' }));
		await userEvent.click(
			page.getByTestId('studio-more-menu').getByRole('menuitemradio', { name: 'Code' })
		);
		await expect.poll(() => screen.container.querySelector('.cm-editor')).not.toBeNull();
		const view = EditorView.findFromDOM(
			screen.container.querySelector('.cm-editor') as HTMLElement
		)!;
		view.dispatch({
			changes: { from: view.state.doc.length, insert: '\n;; edited\n' }
		});
		view.focus();
		await userEvent.keyboard('{Control>}s{/Control}');
		await expect.poll(() => saveSpy.mock.calls.length).toBe(1);
		expect(pinSpy).toHaveBeenCalledWith('wf_1', 1);
		expect(pinSpy.mock.invocationCallOrder[0]).toBeLessThan(saveSpy.mock.invocationCallOrder[0]);
		await screen.unmount();
	});

	it('renders 404 not-found view without mounting studio-canvas', async () => {
		vi.spyOn(core, 'workflowDetail').mockRejectedValue(
			new ApiRequestError(404, 'not_found', 'Not found')
		);
		mockPageState.params = { id: 'wf_missing' };
		mockPageState.url = new URL('http://localhost/workflows/wf_missing/edit');

		const screen = await render(PageComponent);
		await expect.element(screen.getByTestId('studio-not-found')).toBeVisible();
		await expect.element(screen.getByText('Workflow not found')).toBeVisible();
		await expect
			.element(screen.getByRole('link', { name: 'Back to overview' }))
			.toHaveAttribute('href', '/');
		expect(screen.container.querySelector('[data-testid="studio-canvas"]')).toBeNull();
		await screen.unmount();
	});

	it('renders LoadError on 500 and recovers on Try again click', async () => {
		const detailSpy = vi
			.spyOn(core, 'workflowDetail')
			.mockRejectedValueOnce(new ApiRequestError(500, 'server_error', 'Server failure'))
			.mockResolvedValueOnce(makeWorkflow());

		const screen = await render(PageComponent);
		await expect.element(screen.getByTestId('load-error')).toBeVisible();
		await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
		await expect.element(screen.getByTestId('studio-workspace')).toBeVisible();
		expect(detailSpy).toHaveBeenCalledTimes(2);
		await screen.unmount();
	});

	it('enforces viewer RBAC readonly and opens ?run= in A run; Steps leaves it', async () => {
		session.me = {
			org_id: 'org_acme',
			user_id: 'u_viewer',
			email: 'viewer@acme.test',
			name: 'Viewer',
			role: 'viewer',
			scope: 'full',
			permissions: { 'workflow:read': 'allow' }
		};

		vi.spyOn(core, 'workflowDetail').mockResolvedValue(makeWorkflow());
		const runDetail: RunDetail = {
			id: 'run_42',
			workflowId: 'wf_1',
			workflowName: 'Route Smoke',
			spaceId: 'sp_ops',
			spacePath: 'Operations',
			startedBy: 'Manual',
			startedByAt: 'Manual · 10:00',
			startedAt: '2026-11-28T00:00:00Z',
			durationMs: 18,
			status: 'completed',
			statusText: 'Finished',
			decisionId: null,
			runLabel: null,
			version: 1,
			inputs: {},
			state: {},
			stateUpdatedAt: null,
			failedStep: null,
			retriedAt: null,
			retriedFromStep: null,
			parentInstanceId: null,
			executionPhase: null,
			terminationType: null,
			suspensionReason: null,
			queueDurationSeconds: 0,
			processingOverheadSeconds: 0,
			maxMemoryMb: 32,
			guestOutput: null
		};
		const runSteps: RunStep[] = [
			{
				stepId: 'log-hello',
				number: 1,
				stepName: 'log-hello',
				stepType: 'Log',
				kindLabel: 'Log',
				named: true,
				status: 'completed',
				startedAt: '2026-11-28T00:00:00Z',
				durationMs: 18,
				inputs: { message: 'hello' },
				outputs: { ok: true },
				error: null,
				connection: null,
				attempts: []
			}
		];
		vi.spyOn(core, 'run').mockResolvedValue({ data: runDetail, cursor: '1' });
		vi.spyOn(core, 'steps').mockResolvedValue({
			data: {
				count: 1,
				instanceId: 'run_42',
				workflowId: 'wf_1',
				limit: 100,
				offset: 0,
				totalCount: 1,
				steps: runSteps
			},
			cursor: '1'
		});

		mockPageState.url = new URL('http://localhost/workflows/wf_1/edit?run=run_42');
		const screen = await render(PageComponent);

		await expect.element(screen.getByTestId('studio-workspace')).toBeVisible();
		await expect.element(page.getByRole('button', { name: /^Publish$/i })).toBeDisabled();
		await userEvent.click(page.getByRole('button', { name: 'More' }));
		await expect
			.element(page.getByTestId('studio-more-menu').getByRole('menuitem', { name: /^Format$/i }))
			.toBeDisabled();
		await userEvent.keyboard('{Escape}');

		await expect
			.poll(() => screen.container.querySelectorAll('[data-testid="studio-node-run-badge"]').length)
			.toBe(1);

		// A run, named by who started it and when; never by its id.
		await expect
			.element(page.getByTestId('studio-run-picker-button'))
			.toMatchTextContent(/started by hand/);
		expect(page.getByTestId('studio-toolbar').element().textContent).not.toContain('run_42');
		await expect
			.element(page.getByRole('radio', { name: 'A run' }))
			.toHaveAttribute('aria-checked', 'true');

		await userEvent.click(page.getByRole('radio', { name: 'Steps' }));
		expect(mockGoto).toHaveBeenCalledWith('/workflows/wf_1/edit', {
			replaceState: true
		});
		await expect
			.poll(() => screen.container.querySelectorAll('[data-testid="studio-node-run-badge"]').length)
			.toBe(0);

		await screen.unmount();
	});
	it('at phone width shows the steps and recent runs read-only, without the editor', async () => {
		await page.viewport(390, 844);
		const twoStepSource = `(ns spec.route-phone
  (:require [runtara.core :as wf]))

(def config
  {:name "Order Re-Order"
   :durable true})

(defn run [data]
  (let [_ ^{:id "log-stock-check"} (wf/log :info "first")
        _ ^{:id "pause"} (wf/delay 1000)]
    {:ok true}))
`;
		vi.spyOn(core, 'workflowDetail').mockResolvedValue(
			makeWorkflow({ lispSource: twoStepSource, name: 'Order Re-Order' })
		);
		const runsSpy = vi.spyOn(core, 'runs').mockResolvedValue({
			data: runsPage([
				{
					id: 'run_8ed601',
					workflowId: 'wf_1',
					workflowName: 'Order Re-Order',
					spaceId: 'sp_ops',
					spacePath: 'Operations',
					startedBy: 'Manual',
					startedAt: new Date().toISOString(),
					durationMs: 240,
					status: 'completed',
					statusText: 'Finished',
					decisionId: null
				},
				{
					id: 'run_77aa01',
					workflowId: 'wf_1',
					workflowName: 'Order Re-Order',
					spaceId: 'sp_ops',
					spacePath: 'Operations',
					startedBy: 'Lena',
					startedAt: new Date().toISOString(),
					durationMs: 90,
					status: 'failed',
					statusText: 'Failed',
					decisionId: null
				}
			]),
			cursor: '1'
		});

		const screen = await render(PageComponent);
		const phone = screen.getByTestId('studio-phone');
		await expect.element(phone).toBeVisible();
		await expect
			.element(phone.getByRole('heading', { level: 1 }))
			.toHaveTextContent('Order Re-Order');
		await expect
			.element(screen.getByTestId('studio-phone-note'))
			.toHaveTextContent('Editing needs a wider screen.');
		// No toolbar, no canvas: nothing squeezed.
		expect(screen.container.querySelector('[data-testid="studio-toolbar"]')).toBeNull();
		expect(screen.container.querySelector('[data-testid="studio-canvas"]')).toBeNull();
		expect(screen.container.querySelector('[data-testid="studio-workspace"]')).toBeNull();

		// The steps in words, in order.
		const steps = screen.getByTestId('studio-phone-step');
		await expect
			.poll(() => steps.elements().map((e) => e.textContent?.replace(/\s+/g, ' ').trim()))
			.toEqual(['Starts', 'Log stock check Write to the log', 'Pause Wait for a while', 'Done']);

		// Recent runs: dot and word, who and when, each opening its run.
		expect(runsSpy).toHaveBeenCalledWith({ workflowId: 'wf_1', size: 10 });
		const runs = screen.getByTestId('studio-phone-run');
		await expect.poll(() => runs.elements().length).toBe(2);
		expect(runs.first().element().getAttribute('href')).toBe('/runs/run_8ed601');
		expect(runs.first().element().textContent).toMatch(
			/Finished.*Today \d\d:\d\d · started by hand/
		);
		expect(runs.nth(1).element().textContent).toMatch(/Failed.*started by Lena/);
		expect(screen.container.textContent).not.toMatch(/run_8ed601|run_77aa01/);
		// The page is no wider than the phone.
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);
		await screen.unmount();
	});
});
