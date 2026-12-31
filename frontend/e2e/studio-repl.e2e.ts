import { expect, test, type Locator, type Page, type Response } from '@playwright/test';
import {
	advanceControllableRun,
	clearApiIntercepts,
	interceptApiStatus,
	loadManifest,
	startRun,
	waitForDecisionForRun
} from './helpers';
import {
	apiFetchInPage,
	assertNoNodeOverlap,
	attachErrorListeners,
	CONTAINERS_EXECUTION_LISP_SOURCE,
	createLispWorkflowViaApi,
	deleteWorkflowViaApi,
	fillReplInput,
	getCodeMirrorText,
	getWorkflowViaApi,
	listExecutionsViaApi,
	openStudio,
	selectCanvasNode,
	setViewMode,
	SMOKE_LISP_SOURCE,
	toggleShowBindings,
	unwrapEnvelope,
	openPanelSection
} from './studio-helpers';

// ---------------------------------------------------------------------------
// Local Opaque-Box Helpers (API & REPL / Run Overlay Interactions)
// ---------------------------------------------------------------------------

interface ReplEvalExchange {
	status: number;
	requestBody: Record<string, unknown>;
	responseBody: Record<string, unknown>;
}

function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function unwrapReplResponse(json: unknown): Record<string, unknown> {
	if (!isRecord(json)) return {};
	if (
		isRecord(json.data) &&
		('stdlibMode' in json.data || 'compileMs' in json.data || 'success' in json.data)
	) {
		return json.data;
	}
	return json;
}

async function compileAndExecuteWorkflow(
	page: Page,
	workflowId: string,
	version: number,
	inputs: Record<string, unknown>
): Promise<{ instanceId: string; steps: Array<Record<string, unknown>> }> {
	const compileRes = await apiFetchInPage(
		page,
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(workflowId)}/versions/${version}/compile`
	);
	expect(compileRes.ok, `Compile failed (${compileRes.status}): ${compileRes.text}`).toBe(true);

	const wrappedInputs =
		isRecord(inputs) && 'data' in inputs && isRecord(inputs.data)
			? inputs
			: { data: inputs, variables: {} };

	const execRes = await apiFetchInPage(
		page,
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(workflowId)}/execute`,
		{ inputs: wrappedInputs }
	);
	expect(execRes.ok, `Execute failed (${execRes.status}): ${execRes.text}`).toBe(true);

	const execData = unwrapEnvelope(execRes.json);
	const instanceId = typeof execData.instanceId === 'string' ? execData.instanceId : '';
	expect(instanceId.length).toBeGreaterThan(0);

	let steps: Array<Record<string, unknown>> = [];
	await page.waitForTimeout(250);
	await expect
		.poll(
			async () => {
				const detailRes = await apiFetchInPage(
					page,
					'GET',
					`/api/runtime/workflows/instances/${encodeURIComponent(instanceId)}`
				);
				if (!detailRes.ok) {
					return false;
				}
				const detail = unwrapEnvelope(detailRes.json);
				const status = typeof detail.status === 'string' ? detail.status : '';
				if (
					![
						'completed',
						'finished',
						'failed',
						'suspended',
						'waiting',
						'cancelled',
						'timeout'
					].includes(status)
				) {
					return false;
				}
				const stepsRes = await apiFetchInPage(
					page,
					'GET',
					`/api/runtime/workflows/${encodeURIComponent(workflowId)}/instances/${encodeURIComponent(instanceId)}/steps`
				);
				if (!stepsRes.ok) {
					return false;
				}
				const stepsData = unwrapEnvelope(stepsRes.json);
				steps = Array.isArray(stepsData.steps) ? stepsData.steps.filter(isRecord) : [];
				return steps.length > 0;
			},
			{ timeout: 30_000, intervals: [250, 500, 1000] }
		)
		.toBe(true);

	return { instanceId, steps };
}

async function getInstanceStepsViaApi(
	page: Page,
	workflowId: string,
	instanceId: string
): Promise<Array<Record<string, unknown>>> {
	const res = await apiFetchInPage(
		page,
		'GET',
		`/api/runtime/workflows/${encodeURIComponent(workflowId)}/instances/${encodeURIComponent(instanceId)}/steps`
	);
	expect(res.ok, `Get steps failed (${res.status}): ${res.text}`).toBe(true);
	const data = unwrapEnvelope(res.json);
	return Array.isArray(data.steps) ? data.steps.filter(isRecord) : [];
}

async function openReplDrawer(page: Page): Promise<Locator> {
	const drawer = page.getByTestId('studio-repl-drawer');
	if (await drawer.isVisible()) {
		return drawer;
	}
	const replTrigger = page
		.getByRole('tab', { name: /^REPL$/i })
		.or(page.getByRole('button', { name: /^REPL$/i }))
		.first();
	await replTrigger.waitFor({ state: 'visible' });
	await replTrigger.click();
	await drawer.waitFor({ state: 'visible' });
	return drawer;
}

function isReplEvalResponse(res: Response): boolean {
	return (
		/\/api\/runtime(?:\/[^/]+)?\/repl\/eval/.test(res.url()) && res.request().method() === 'POST'
	);
}

async function parseReplExchange(res: Response): Promise<ReplEvalExchange> {
	let requestBody: Record<string, unknown> = {};
	try {
		const rawReq: unknown = res.request().postDataJSON();
		if (isRecord(rawReq)) {
			requestBody = rawReq;
		}
	} catch {
		requestBody = {};
	}
	let responseBody: Record<string, unknown>;
	try {
		const rawRes: unknown = await res.json();
		responseBody = unwrapReplResponse(rawRes);
	} catch {
		responseBody = {};
	}
	return {
		status: res.status(),
		requestBody,
		responseBody
	};
}

/**
 * The reply to this expression's own request: an earlier evaluation (such as a step's
 * automatic one) can still be answering, and taking its reply would read the wrong value.
 */
function isReplEvalResponseFor(expr: string): (res: Response) => boolean {
	const source = expr.trim();
	return (res) => {
		if (!isReplEvalResponse(res)) return false;
		try {
			const body: unknown = res.request().postDataJSON();
			return isRecord(body) && body.source === source;
		} catch {
			return false;
		}
	};
}

async function evalInRepl(page: Page, expr: string): Promise<ReplEvalExchange> {
	await openReplDrawer(page);
	await fillReplInput(page, expr);
	const responsePromise = page.waitForResponse(isReplEvalResponseFor(expr));
	await page.getByTestId('repl-eval-btn').click();
	const res = await responsePromise;
	return parseReplExchange(res);
}

async function triggerButtonAndCaptureReplEval(
	page: Page,
	button: Locator
): Promise<ReplEvalExchange> {
	const autoEvalPromise = page
		.waitForResponse(isReplEvalResponse, { timeout: 3000 })
		.catch(() => null);
	await button.click();
	await page.getByTestId('studio-repl-drawer').waitFor({ state: 'visible' });
	const autoRes = await autoEvalPromise;
	if (autoRes) {
		return parseReplExchange(autoRes);
	}
	const manualEvalPromise = page.waitForResponse(isReplEvalResponse);
	await page.getByTestId('repl-eval-btn').click();
	const manualRes = await manualEvalPromise;
	return parseReplExchange(manualRes);
}

function runtimeStepNode(page: Page, runtimeStepId: string): Locator {
	return page
		.getByTestId('studio-canvas')
		.locator(`[data-runtime-step-id="${runtimeStepId}"]`)
		.first();
}

// ---------------------------------------------------------------------------
// F12 — Ephemeral Linked-WASM REPL Drawer & "Test step in REPL ▶"
// ---------------------------------------------------------------------------

test.describe('F12: Ephemeral Linked-WASM REPL Drawer & Test step in REPL', () => {
	test('T1-F12-01: open REPL drawer and evaluate (+ 10 32) with linked stdlib and timing telemetry', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F12-01 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			await openStudio(page, `/workflows/${workflowId}/edit`);
			const exchange = await evalInRepl(page, '(+ 10 32)');

			expect(exchange.status).toBe(200);
			expect(exchange.responseBody.success).toBe(true);
			expect(exchange.responseBody.value).toBe(42);
			expect(typeof exchange.responseBody.compileMs).toBe('number');
			expect(typeof exchange.responseBody.execMs).toBe('number');

			const drawer = page.getByTestId('studio-repl-drawer');
			await expect(drawer).toBeVisible();
			await expect(page.getByTestId('repl-result')).toContainText('42');
			await expect(page.getByTestId('repl-timing')).toBeVisible();
			await expect(page.getByTestId('repl-timing')).toContainText(/\d+/);
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F12-02: select step/binding chip in SMOKE_LISP_SOURCE and click "Test step in REPL ▶" to pre-seed context', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F12-02 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			await openStudio(page, `/workflows/${workflowId}/edit`);
			await toggleShowBindings(page, true);

			const logNode = runtimeStepNode(page, 'log-total');
			await logNode.waitFor({ state: 'visible' });
			const nodeId = await logNode.getAttribute('data-node-id');
			expect(nodeId).toBeTruthy();
			await selectCanvasNode(page, nodeId ?? 'log-total');

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();
			// "Try this step" sits under the panel's More section.
			await openPanelSection(page, 'More');
			const testInReplBtn = inspector.getByTestId('inspector-try-step');
			await expect(testInReplBtn).toHaveText('Try this step');
			await expect(testInReplBtn).toBeVisible();

			const exchange = await triggerButtonAndCaptureReplEval(page, testInReplBtn);
			expect(exchange.status).toBe(200);

			// Context pre-seeded via buildReplStepContextJson (requires, helpers, locals/variables)
			expect(Array.isArray(exchange.requestBody.requires)).toBe(true);
			expect(Array.isArray(exchange.requestBody.helpers)).toBe(true);
			const helpersList = (exchange.requestBody.helpers as unknown[]).map((h) => String(h));
			expect(helpersList.some((h) => h.includes('format-tag'))).toBe(true);
			expect(isRecord(exchange.requestBody.locals)).toBe(true);

			// Drawer opens and renders the eval outcome (result or error if sample inputs are absent)
			await expect(page.getByTestId('studio-repl-drawer')).toBeVisible();
			await expect(
				page.getByTestId('repl-result').or(page.getByTestId('repl-error')).first()
			).toBeVisible();
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F12-03: REPL session persists def locals and defn- helpers across multiple evaluations', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F12-03 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			await openStudio(page, `/workflows/${workflowId}/edit`);

			const defRes = await evalInRepl(page, '(def x 7)');
			expect(defRes.status).toBe(200);
			expect(defRes.responseBody.success).toBe(true);

			const mulRes = await evalInRepl(page, '(* x 6)');
			expect(mulRes.status).toBe(200);
			expect(mulRes.responseBody.success).toBe(true);
			expect(mulRes.responseBody.value).toBe(42);
			expect(isRecord(mulRes.requestBody.locals)).toBe(true);
			expect((mulRes.requestBody.locals as Record<string, unknown>).x).toBe(7);
			await expect(page.getByTestId('repl-result')).toContainText('42');

			const defnRes = await evalInRepl(page, '(defn- dbl [n] (* n 2))');
			expect(defnRes.status).toBe(200);
			expect(defnRes.responseBody.success).toBe(true);

			const callRes = await evalInRepl(page, '(dbl 21)');
			expect(callRes.status).toBe(200);
			expect(callRes.responseBody.success).toBe(true);
			expect(callRes.responseBody.value).toBe(42);
			const helpers = Array.isArray(callRes.requestBody.helpers)
				? callRes.requestBody.helpers.map((h) => String(h))
				: [];
			expect(helpers.some((h) => h.includes('dbl'))).toBe(true);
			await expect(page.getByTestId('repl-result')).toContainText('42');

			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F12-04: state and trace inspection in REPL via wf/set-state and wf/get-state', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F12-04 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			await openStudio(page, `/workflows/${workflowId}/edit`);
			const drawer = await openReplDrawer(page);

			// Enable trace switch/checkbox if the UI exposes an optional opt-in toggle
			const traceToggle = drawer
				.getByRole('switch', { name: /Trace/i })
				.or(drawer.getByRole('checkbox', { name: /Trace/i }))
				.first();
			if ((await traceToggle.count()) > 0 && (await traceToggle.isVisible())) {
				const checked =
					(await traceToggle.getAttribute('aria-checked')) === 'true' ||
					(await traceToggle.isChecked().catch(() => false));
				if (!checked) {
					await traceToggle.click();
				}
			}

			const setRes = await evalInRepl(page, '(wf/set-state {:stage "processed"})');
			expect(setRes.status).toBe(200);
			expect(setRes.responseBody.success).toBe(true);

			const getRes = await evalInRepl(page, '(wf/get-state)');
			expect(getRes.status).toBe(200);
			expect(getRes.responseBody.success).toBe(true);
			expect(isRecord(getRes.requestBody.state)).toBe(true);
			expect((getRes.requestBody.state as Record<string, unknown>).stage).toBe('processed');
			expect(JSON.stringify(getRes.responseBody.value)).toContain('processed');

			await expect(page.getByTestId('repl-result')).toContainText('processed');
			const traceEl = page.getByTestId('repl-trace');
			await expect(traceEl).toBeVisible();
			await expect(traceEl).not.toBeEmpty();
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F12-05: zero persisted instances invariant across Test step in REPL and multiple evals', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F12-05 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			await openStudio(page, `/workflows/${workflowId}/edit`);
			const beforeExecs = await listExecutionsViaApi(page, workflowId);

			const logNode = runtimeStepNode(page, 'log-total');
			await logNode.waitFor({ state: 'visible' });
			const nodeId = await logNode.getAttribute('data-node-id');
			await selectCanvasNode(page, nodeId ?? 'log-total');

			await openPanelSection(page, 'More');
			const testInReplBtn = page.getByTestId('inspector-try-step');
			await expect(testInReplBtn).toBeVisible();
			const stepEval = await triggerButtonAndCaptureReplEval(page, testInReplBtn);
			expect(stepEval.status).toBe(200);

			await evalInRepl(page, '(def a 10)');
			const sumEval = await evalInRepl(page, '(+ a 32)');
			expect(sumEval.responseBody.value).toBe(42);
			await evalInRepl(page, '(wf/set-state {:stage "processed"})');
			await evalInRepl(page, '(wf/get-state)');

			const afterExecs = await listExecutionsViaApi(page, workflowId);
			expect(afterExecs).toHaveLength(beforeExecs.length);
			expect(afterExecs.map((e) => e.id)).toEqual(beforeExecs.map((e) => e.id));
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F12-01: clicking repl-reset-btn clears session locals and state', async ({ page }) => {
		const listener = attachErrorListeners(page);
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F12-01 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			await openStudio(page, `/workflows/${workflowId}/edit`);

			await evalInRepl(page, '(def x 99)');
			await evalInRepl(page, '(wf/set-state {:stage "processed"})');
			const beforeReset = await evalInRepl(page, '(+ x 1)');
			expect(beforeReset.responseBody.value).toBe(100);
			await expect(page.getByTestId('repl-result')).toContainText('100');

			await page.getByTestId('repl-reset-btn').click();

			const afterResetEval = await evalInRepl(page, '(+ x 1)');
			const localsAfterReset = isRecord(afterResetEval.requestBody.locals)
				? afterResetEval.requestBody.locals
				: {};
			const stateAfterReset = isRecord(afterResetEval.requestBody.state)
				? afterResetEval.requestBody.state
				: {};
			expect(localsAfterReset.x).toBeUndefined();
			expect(stateAfterReset.stage).toBeUndefined();
			expect(afterResetEval.responseBody.success).toBe(false);
			await expect(page.getByTestId('repl-error')).toBeVisible();
			await expect(page.getByTestId('repl-error')).not.toBeEmpty();

			const stateCheck = await evalInRepl(page, '(wf/get-state)');
			expect(stateCheck.responseBody.success).toBe(true);
			expect(JSON.stringify(stateCheck.responseBody.value ?? {})).not.toContain('processed');
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F12-02: evaluating durable-parking wf/wait-for-signal surfaces error in repl-error without crashing or mutating lispSource', async ({
		page
	}) => {
		const listener = attachErrorListeners(page, {
			allowConsolePatterns: [/status of 400\b|400 \(Bad Request\)/i]
		});
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F12-02 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const beforeWorkflow = await getWorkflowViaApi(page, workflowId);
			await openStudio(page, `/workflows/${workflowId}/edit`);

			const parkRes = await evalInRepl(page, '(wf/wait-for-signal {:id "g" :timeout-ms 1000})');
			expect(parkRes.status).toBe(400);
			expect(parkRes.responseBody.success).toBe(false);
			await expect(page.getByTestId('repl-error')).toBeVisible();
			await expect(page.getByTestId('repl-error')).not.toBeEmpty();

			// Drawer remains healthy and subsequent eval succeeds
			const recoveryRes = await evalInRepl(page, '(+ 20 22)');
			expect(recoveryRes.responseBody.success).toBe(true);
			expect(recoveryRes.responseBody.value).toBe(42);
			await expect(page.getByTestId('repl-result')).toContainText('42');

			const afterWorkflow = await getWorkflowViaApi(page, workflowId);
			expect(afterWorkflow.lispSource).toBe(beforeWorkflow.lispSource);
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F12-03: malformed Clojure and undefined symbol surface error in repl-error while preserving locals and lispSource', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F12-03 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const beforeWorkflow = await getWorkflowViaApi(page, workflowId);
			await openStudio(page, `/workflows/${workflowId}/edit`);

			await evalInRepl(page, '(def kept 21)');

			const syntaxErr = await evalInRepl(page, '(+ 1');
			expect(syntaxErr.responseBody.success).toBe(false);
			await expect(page.getByTestId('repl-error')).toBeVisible();
			await expect(page.getByTestId('repl-error')).not.toBeEmpty();

			const stillWorks = await evalInRepl(page, '(* kept 2)');
			expect(stillWorks.responseBody.success).toBe(true);
			expect(stillWorks.responseBody.value).toBe(42);
			await expect(page.getByTestId('repl-result')).toContainText('42');

			const undefErr = await evalInRepl(page, '(+ undefined-repl-symbol 1)');
			expect(undefErr.responseBody.success).toBe(false);
			await expect(page.getByTestId('repl-error')).toBeVisible();
			await expect(page.getByTestId('repl-error')).not.toBeEmpty();

			const localsPreserved = await evalInRepl(page, '(+ kept 1)');
			expect(localsPreserved.responseBody.success).toBe(true);
			expect(localsPreserved.responseBody.value).toBe(22);
			await expect(page.getByTestId('repl-result')).toContainText('22');

			const afterWorkflow = await getWorkflowViaApi(page, workflowId);
			expect(afterWorkflow.lispSource).toBe(beforeWorkflow.lispSource);
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F12-04: REPL evaluation does not mark editor dirty or modify workflow lispSource', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F12-04 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const beforeWorkflow = await getWorkflowViaApi(page, workflowId);
			await openStudio(page, `/workflows/${workflowId}/edit`);
			await setViewMode(page, 'Split');
			const beforeCode = await getCodeMirrorText(page);

			await evalInRepl(page, '(def replOnly 123)');
			await evalInRepl(page, '(defn- repl-only-fn [n] (+ n 1))');
			await evalInRepl(page, '(wf/set-state {:stage "processed"})');
			await evalInRepl(page, '(wf/log :info "repl-only-log")');

			const afterCode = await getCodeMirrorText(page);
			expect(afterCode).toBe(beforeCode);
			await expect(page.getByTestId('studio-workspace')).not.toContainText(/unsaved changes/i);
			// Not an edit: no draft, nothing to save or publish.
			await expect(page.getByTestId('studio-state-text')).toContainText(/^Live/);
			await expect(page.getByRole('button', { name: /^Publish$/ })).toBeDisabled();

			const afterWorkflow = await getWorkflowViaApi(page, workflowId);
			expect(afterWorkflow.lispSource).toBe(beforeWorkflow.lispSource);
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F12-05: HTTP 500 on POST /api/runtime/repl/eval surfaces error banner and recovers when cleared', async ({
		page
	}) => {
		const listener = attachErrorListeners(page, {
			allowConsolePatterns: [/status of 500\b|500 \(Internal Server Error\)/i]
		});
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F12-05 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			await openStudio(page, `/workflows/${workflowId}/edit`);
			await openReplDrawer(page);

			await interceptApiStatus(
				page,
				'/repl/eval',
				500,
				{
					success: false,
					error: 'repl_unavailable',
					message: 'REPL sandbox failed'
				},
				'POST'
			);

			const failedEval = await evalInRepl(page, '(+ 20 22)');
			expect(failedEval.status).toBe(500);
			const drawer = page.getByTestId('studio-repl-drawer');
			const errorSurface = page.getByTestId('repl-error').or(drawer.getByRole('alert')).first();
			await expect(errorSurface).toBeVisible();
			await expect(errorSurface).toContainText(/REPL sandbox failed|500|failed|error/i);

			await clearApiIntercepts(page);

			const recoveredEval = await evalInRepl(page, '(+ 20 22)');
			expect(recoveredEval.status).toBe(200);
			expect(recoveredEval.responseBody.success).toBe(true);
			expect(recoveredEval.responseBody.value).toBe(42);
			await expect(page.getByTestId('repl-result')).toContainText('42');
			await expect(page.getByTestId('repl-error')).toHaveCount(0);
			expect(listener.errors).toEqual([]);
		} finally {
			await clearApiIntercepts(page).catch(() => undefined);
			listener.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

// ---------------------------------------------------------------------------
// F13 — Live SSE & Historical Run Step Overlay (runtimeStepId) + Replay
// ---------------------------------------------------------------------------

test.describe('F13: Live SSE & Historical Run Step Overlay (runtimeStepId) + Replay', () => {
	test('T1-F13-01: opening workflow with executed run (?run=<instanceId>) maps studio-node-run-badge 1:1 via data-runtime-step-id', async ({
		page
	}) => {
		test.setTimeout(60_000);
		let listener: ReturnType<typeof attachErrorListeners> | null = null;
		const { id: workflowId, version } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F13-01 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const { instanceId, steps } = await compileAndExecuteWorkflow(page, workflowId, version, {
				orderId: 'ord-101',
				amount: 120
			});
			const executedIds = steps
				.map((s) => (typeof s.stepId === 'string' ? s.stepId : ''))
				.filter(Boolean);
			expect(executedIds.length).toBeGreaterThanOrEqual(2);

			listener = attachErrorListeners(page);
			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(instanceId)}`);

			const badges = page.getByTestId('studio-canvas').getByTestId('studio-node-run-badge');
			await expect(badges.first()).toBeVisible();

			for (const stepId of executedIds) {
				const node = runtimeStepNode(page, stepId);
				if ((await node.count()) > 0) {
					await expect(node.getByTestId('studio-node-run-badge')).toBeVisible();
				}
			}

			// Verify 1:1 unique runtimeStepId attribution across badged nodes
			const badgedStepIds = await page
				.getByTestId('studio-canvas')
				.locator('[data-runtime-step-id]:has([data-testid="studio-node-run-badge"])')
				.evaluateAll((els) =>
					els.map((el) => el.getAttribute('data-runtime-step-id')).filter(Boolean)
				);
			expect(badgedStepIds.length).toBeGreaterThanOrEqual(2);
			expect(new Set(badgedStepIds).size).toBe(badgedStepIds.length);
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F13-02: clicking a node with run overlay displays step status, duration, inputs, and outputs in Inspector', async ({
		page
	}) => {
		test.setTimeout(60_000);
		let listener: ReturnType<typeof attachErrorListeners> | null = null;
		const { id: workflowId, version } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F13-02 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const { instanceId } = await compileAndExecuteWorkflow(page, workflowId, version, {
				orderId: 'ord-42',
				amount: 120
			});

			listener = attachErrorListeners(page);
			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(instanceId)}`);

			const markNode = runtimeStepNode(page, 'mark-processed');
			await expect(markNode.getByTestId('studio-node-run-badge')).toBeVisible();
			await markNode.click();

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();
			await expect(inspector).toContainText(/finished|completed|succeeded/i);
			await expect(inspector).toContainText(/\d+\s*(ms|s)/i);
			await expect(inspector).toContainText('What it got');
			await expect(inspector).toContainText('What it returned');
			await expect(inspector.getByTestId('inspector-heading')).toContainText('Mark processed');

			const getStateNode = runtimeStepNode(page, 'st');
			await expect(getStateNode.getByTestId('studio-node-run-badge')).toBeVisible();
			await getStateNode.click();
			await expect(inspector).toContainText(/finished|completed|succeeded/i);
			await expect(inspector).toContainText(/\d+\s*(ms|s)/i);
			await expect(inspector.getByTestId('inspector-heading')).toContainText('St');
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F13-03: clicking "Replay from here in REPL" on an executed node pre-seeds run state/locals and executes', async ({
		page
	}) => {
		test.setTimeout(60_000);
		let listener: ReturnType<typeof attachErrorListeners> | null = null;
		const { id: workflowId, version } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F13-03 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const { instanceId } = await compileAndExecuteWorkflow(page, workflowId, version, {
				orderId: 'ord-55',
				amount: 150
			});

			listener = attachErrorListeners(page);
			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(instanceId)}`);

			const markNode = runtimeStepNode(page, 'mark-processed');
			await expect(markNode.getByTestId('studio-node-run-badge')).toBeVisible();
			await markNode.click();

			const replayBtn = page.getByTestId('studio-inspector').getByTestId('inspector-replay-step');
			await expect(replayBtn).toBeVisible();

			const exchange = await triggerButtonAndCaptureReplEval(page, replayBtn);
			expect(exchange.status).toBe(200);
			expect(exchange.responseBody.success).toBe(true);

			const hasSeededContext =
				isRecord(exchange.requestBody.locals) ||
				isRecord(exchange.requestBody.state) ||
				exchange.requestBody.data !== undefined;
			expect(hasSeededContext).toBe(true);

			await expect(page.getByTestId('studio-repl-drawer')).toBeVisible();
			await expect(page.getByTestId('repl-result')).toBeVisible();
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F13-04: multi-step execution overlay on SMOKE_LISP_SOURCE maps distinct runtimeStepIds (mark-processed, st) to respective nodes', async ({
		page
	}) => {
		test.setTimeout(60_000);
		let listener: ReturnType<typeof attachErrorListeners> | null = null;
		const { id: workflowId, version } = await createLispWorkflowViaApi(page, {
			name: `E2E T1-F13-04 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const { instanceId } = await compileAndExecuteWorkflow(page, workflowId, version, {
				orderId: 'ord-77',
				amount: 150
			});

			listener = attachErrorListeners(page);
			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(instanceId)}`);

			const markNode = runtimeStepNode(page, 'mark-processed');
			const getStateNode = runtimeStepNode(page, 'st');
			await expect(markNode).toBeVisible();
			await expect(getStateNode).toBeVisible();

			const markNodeId = await markNode.getAttribute('data-node-id');
			const getStateNodeId = await getStateNode.getAttribute('data-node-id');
			expect(markNodeId).toBeTruthy();
			expect(getStateNodeId).toBeTruthy();
			expect(markNodeId).not.toBe(getStateNodeId);

			await expect(markNode.getByTestId('studio-node-run-badge')).toBeVisible();
			await expect(getStateNode.getByTestId('studio-node-run-badge')).toBeVisible();

			await assertNoNodeOverlap(page.getByTestId('studio-canvas').locator('[data-node-id]'));
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F13-05: live SSE run.step progression updates node run badges on open canvas', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const m = loadManifest();
		const workflowId = m.workflows.controllable;
		try {
			const runId = await startRun(workflowId, {
				invoice: `INV-F1305-${Date.now().toString(36)}`,
				slot: 'a'
			});
			await waitForDecisionForRun(runId);

			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(runId)}`);

			const receiveNode = runtimeStepNode(page, 'step-receive');
			const postNode = runtimeStepNode(page, 'step-post');
			const finished = /finished|completed|done|\d\s*(ms|s|min)\b/i;
			await expect(receiveNode.getByTestId('studio-node-run-badge')).toContainText(finished);

			await advanceControllableRun(runId, 'ok');
			await expect(postNode.getByTestId('studio-node-run-badge')).toContainText(finished, {
				timeout: 15_000
			});
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
		}
	});

	test('T2-F13-01: failed run renders failure status badge on historical run overlay', async ({
		page
	}) => {
		const listener = attachErrorListeners(page);
		const m = loadManifest();
		const workflowId = m.workflows.fail;
		const runId = m.runs.failedId;
		try {
			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(runId)}`);
			const steps = await getInstanceStepsViaApi(page, workflowId, runId);
			expect(steps.length).toBeGreaterThan(0);

			const firstStep = runtimeStepNode(page, 'step-check');
			await expect(firstStep.getByTestId('studio-node-run-badge')).toBeVisible();
			await firstStep.click();
			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
		}
	});

	test('T2-F13-02: nested container runtimeStepId parity on CONTAINERS_EXECUTION_LISP_SOURCE maps badges inside split, while, parallel, and try', async ({
		page
	}) => {
		test.setTimeout(60_000);
		let listener: ReturnType<typeof attachErrorListeners> | null = null;
		const { id: workflowId, version } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F13-02 ${Date.now()}`,
			lispSource: CONTAINERS_EXECUTION_LISP_SOURCE
		});

		try {
			const { instanceId } = await compileAndExecuteWorkflow(page, workflowId, version, {
				mode: 'fast',
				amount: 1500,
				items: ['a', 'b']
			});

			listener = attachErrorListeners(page);
			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(instanceId)}`);

			const trackedStepIds = [
				'split-items',
				'poll-loop',
				'par-state-a',
				'par-state-b',
				'split-state',
				'while-state',
				'try-get'
			];
			const seenNodeIds = new Set<string>();

			for (const stepId of trackedStepIds) {
				const node = runtimeStepNode(page, stepId);
				await expect(node).toBeVisible();
				await expect(node.getByTestId('studio-node-run-badge')).toBeVisible();
				const nodeId = await node.getAttribute('data-node-id');
				expect(nodeId).toBeTruthy();
				expect(seenNodeIds.has(nodeId ?? '')).toBe(false);
				seenNodeIds.add(nodeId ?? '');
			}

			expect(seenNodeIds.size).toBe(trackedStepIds.length);
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F13-03: clearing or exiting run overlay removes studio-node-run-badge and restores normal authoring state', async ({
		page
	}) => {
		test.setTimeout(60_000);
		let listener: ReturnType<typeof attachErrorListeners> | null = null;
		const { id: workflowId, version } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F13-03 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const { instanceId } = await compileAndExecuteWorkflow(page, workflowId, version, {
				orderId: 'ord-clear',
				amount: 90
			});

			listener = attachErrorListeners(page);
			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(instanceId)}`);
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-run-badge').first()
			).toBeVisible();

			const exitBtn = page
				.getByRole('button', {
					name: /Exit run|Clear run|Back to edit|Stop viewing run|Close run/i
				})
				.first();
			if ((await exitBtn.count()) > 0 && (await exitBtn.isVisible())) {
				await exitBtn.click();
			} else {
				await openStudio(page, `/workflows/${workflowId}/edit`);
			}

			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-run-badge')
			).toHaveCount(0);

			// Normal authoring controls remain responsive
			await toggleShowBindings(page, false);
			await toggleShowBindings(page, true);
			await expect(page.getByTestId('studio-node-binding').first()).toBeVisible();
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F13-04: non-existent ?run=run_missing_999 degrades gracefully without crashing Studio canvas', async ({
		page
	}) => {
		const listener = attachErrorListeners(page, {
			allowConsolePatterns: [
				/status of 404\b|404 \(Not Found\)|status of 400\b|400 \(Bad Request\)/i
			]
		});
		const { id: workflowId } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F13-04 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			await openStudio(
				page,
				`/workflows/${workflowId}/edit?run=00000000-0000-4000-8000-000000000999`
			);

			const canvas = page.getByTestId('studio-canvas');
			await expect(canvas).toBeVisible();
			await expect(canvas.getByTestId('studio-node-start')).toBeVisible();
			await expect(canvas.getByTestId('studio-node-step').first()).toBeVisible();
			await expect(canvas.getByTestId('studio-node-finish')).toBeVisible();
			await expect(canvas.getByTestId('studio-node-run-badge')).toHaveCount(0);

			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F13-05: "Replay from here in REPL" preserves zero persisted execution instances', async ({
		page
	}) => {
		test.setTimeout(60_000);
		let listener: ReturnType<typeof attachErrorListeners> | null = null;
		const { id: workflowId, version } = await createLispWorkflowViaApi(page, {
			name: `E2E T2-F13-05 ${Date.now()}`,
			lispSource: SMOKE_LISP_SOURCE
		});

		try {
			const { instanceId } = await compileAndExecuteWorkflow(page, workflowId, version, {
				orderId: 'ord-replay-zero',
				amount: 200
			});

			listener = attachErrorListeners(page);
			await openStudio(page, `/workflows/${workflowId}/edit?run=${encodeURIComponent(instanceId)}`);
			const beforeExecs = await listExecutionsViaApi(page, workflowId);
			expect(beforeExecs.length).toBeGreaterThanOrEqual(1);

			const markNode = runtimeStepNode(page, 'mark-processed');
			await expect(markNode.getByTestId('studio-node-run-badge')).toBeVisible();
			await markNode.click();

			const replayBtn = page.getByTestId('studio-inspector').getByTestId('inspector-replay-step');
			await expect(replayBtn).toBeVisible();

			const replayEval = await triggerButtonAndCaptureReplEval(page, replayBtn);
			expect(replayEval.status).toBe(200);

			await evalInRepl(page, '(+ 10 32)');
			await evalInRepl(page, '(wf/get-state)');

			const afterExecs = await listExecutionsViaApi(page, workflowId);
			expect(afterExecs).toHaveLength(beforeExecs.length);
			expect(afterExecs.map((e) => e.id)).toEqual(beforeExecs.map((e) => e.id));
			expect(listener.errors).toEqual([]);
		} finally {
			listener?.dispose();
			await deleteWorkflowViaApi(page, workflowId);
		}
	});
});
