import { expect, test, type Locator, type Page } from '@playwright/test';
import {
	assertNoNodeOverlap,
	attachErrorListeners,
	bootstrapAppOrigin,
	boxOf,
	clearApiIntercepts,
	CONTAINERS_LISP_SOURCE,
	createEmptyWorkflowViaApi,
	createLispWorkflowViaApi,
	DATAFLOW_SHADOWING_LISP_SOURCE,
	deleteWorkflowViaApi,
	getCodeMirrorText,
	getWorkflowViaApi,
	hoverCanvasNode,
	interceptApiStatus,
	INVALID_SYNTAX_LISP_SOURCE,
	MINIMAL_SINGLE_EXPR_LISP_SOURCE,
	openStudio,
	openStudioMoreMenu,
	closeStudioMoreMenu,
	expectDraftSaved,
	getWorkflowSourceViaApi,
	reloadStudio,
	saveNow,
	studioStateText,
	waitForSourceSave,
	replaceCodeMirrorText,
	routePermissions,
	selectCanvasNode,
	setViewMode,
	SMOKE_LISP_SOURCE,
	toggleDataFlow,
	toggleShowBindings,
	tryUpdateLispSourceViaApi,
	waitForStudioReady
} from './studio-helpers';

function uniqueName(prefix: string): string {
	return `${prefix}-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
}

async function navigateKeepingSession(page: Page, path: string): Promise<void> {
	await page.goto(path);
}

async function createAndOpenLispWorkflow(
	page: Page,
	opts: {
		name: string;
		description?: string;
		lispSource: string;
		layoutSidecar?: Record<string, unknown>;
	}
): Promise<{ id: string; version: number }> {
	const created = await createLispWorkflowViaApi(page, opts);
	await openStudio(page, `/workflows/${encodeURIComponent(created.id)}/edit`);
	return created;
}

function canvasNodes(page: Page): Locator {
	return page.getByTestId('studio-canvas').locator('[data-node-id]');
}

/** A canvas node by its id, or by the step id the run reports for it. */
/** A `fail`'s card: no run step, so it is found by the error's `:name`, which labels it. */
function failCard(page: Page, name: string): Locator {
	return page
		.getByTestId('studio-canvas')
		.locator('[data-node-kind="Error"]')
		.filter({ hasText: name })
		.first();
}

function canvasNodeById(page: Page, nodeId: string): Locator {
	return page
		.getByTestId('studio-canvas')
		.locator(`[data-node-id="${nodeId}"], [data-runtime-step-id="${nodeId}"]`)
		.first();
}

async function requireNodeId(locator: Locator): Promise<string> {
	await locator.waitFor({ state: 'visible' });
	const id = await locator.getAttribute('data-node-id');
	expect(id).toBeTruthy();
	return id ?? '';
}

/** The draft saves itself after edits; Cmd/Ctrl+S saves now (layout-only changes). */
async function clickSave(page: Page): Promise<void> {
	await saveNow(page);
}

function noteCards(page: Page): Locator {
	return page.getByTestId('studio-canvas').getByTestId('studio-note-card');
}

/** A step's note is written in the panel's Note field (it becomes a comment in the source). */
async function setStepNote(page: Page, nodeId: string, text: string): Promise<void> {
	await selectCanvasNode(page, nodeId);
	const field = page.getByTestId('studio-inspector').getByLabel('Note', { exact: true });
	await field.fill(text);
	await field.blur();
}

function isBoxInside(
	inner: { x: number; y: number; width: number; height: number },
	outer: { x: number; y: number; width: number; height: number },
	tolerance = 4
): boolean {
	return (
		inner.x >= outer.x - tolerance &&
		inner.y >= outer.y - tolerance &&
		inner.x + inner.width <= outer.x + outer.width + tolerance &&
		inner.y + inner.height <= outer.y + outer.height + tolerance
	);
}

// ============================================================================
// F01 — Create & Open DSL 4.0 Workflow
// ============================================================================

test.describe('F01 · Create & Open DSL 4.0 Workflow — Tier 1', () => {
	test('T1-F01-01: Create and open DSL 4.0 workflow via API and /workflows/[id]', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f01-create-open'),
				description: 'F01 create and open smoke',
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await expect(page).toHaveURL(new RegExp(`/workflows/${workflowId}`));
			await expect(page.getByTestId('studio-workspace')).toBeVisible();
			await expect(page.getByTestId('studio-canvas')).toBeVisible();
			await expect(page.getByTestId('studio-node-start')).toBeVisible();
			await expect(page.getByTestId('studio-node-finish')).toBeVisible();
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F01-02: /new wizard flow creates a DSL 4.0 workflow and opens in Studio', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let createdId = '';
		try {
			const wfName = uniqueName('f01-wizard');
			const target = '/new';
			await navigateKeepingSession(page, target);

			const wizard = page.getByTestId('new-workflow-page');
			const workspace = page.getByTestId('studio-workspace');
			await wizard.or(workspace).first().waitFor({ state: 'visible' });

			if (await wizard.isVisible()) {
				await page.getByTestId('source-request').click();
				await page.getByTestId('send-sample').click();
				const nameInput = page.getByTestId('workflow-name');
				await nameInput.waitFor({ state: 'visible' });
				await nameInput.fill(wfName);
				await page.getByTestId('open-editor').click();
				await page.waitForURL(/\/workflows\/[^/?]+/);
			}

			await waitForStudioReady(page);
			await expect(page.getByTestId('studio-workspace')).toBeVisible();
			await expect(page.getByTestId('studio-canvas')).toBeVisible();
			await expect(page.getByTestId('studio-node-start')).toBeVisible();

			const match = /\/workflows\/([^/?]+)/.exec(page.url());
			expect(match).not.toBeNull();
			createdId = match ? decodeURIComponent(match[1]) : '';
			expect(createdId).toBeTruthy();

			const stored = await getWorkflowSourceViaApi(page, createdId);
			expect(typeof stored.source).toBe('string');
			await setViewMode(page, 'Split');
			expect((await getCodeMirrorText(page)).length).toBeGreaterThan(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (createdId) await deleteWorkflowViaApi(page, createdId);
		}
	});

	test('T1-F01-03: /workflows/[id]/edit redirects or aliases cleanly to Studio', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createLispWorkflowViaApi(page, {
				name: uniqueName('f01-edit-alias'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await navigateKeepingSession(page, `/workflows/${encodeURIComponent(workflowId)}/edit`);
			await waitForStudioReady(page);

			await expect(page).toHaveURL(new RegExp(`/workflows/${workflowId}(?:/edit)?`));
			await expect(page.getByTestId('studio-workspace')).toBeVisible();
			await expect(page.getByTestId('studio-canvas')).toBeVisible();
			await expect(page.getByTestId('studio-node-start')).toBeVisible();
			await expect(page.getByTestId('studio-node-finish')).toBeVisible();
			await expect(canvasNodeById(page, 'log-total')).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F01-04: Start, Finish, effectful steps, bindings, and branches render on load', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f01-nodes-rendered'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			const canvas = page.getByTestId('studio-canvas');
			await expect(canvas.getByTestId('studio-node-start')).toHaveCount(1);
			await expect(canvas.getByTestId('studio-node-finish')).toHaveCount(1);
			await expect(canvasNodeById(page, 'log-total')).toBeVisible();
			await expect(canvasNodeById(page, 'mark-processed')).toBeVisible();
			await expect(canvas.locator('[data-node-kind="GetState"]')).toHaveCount(1);
			await expect(canvas.getByTestId('studio-node-branch-header')).toHaveCount(1);
			await expect(canvas.getByTestId('studio-node-merge')).toHaveCount(1);

			const bindings = canvas.getByTestId('studio-node-binding');
			await expect(bindings.filter({ hasText: 'tag' }).first()).toBeVisible();
			await expect(bindings.filter({ hasText: 'tax' }).first()).toBeVisible();
			await expect(bindings.filter({ hasText: 'total' }).first()).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F01-05: GET /api/runtime/workflows/{id} returns lispSource matching Studio code pane', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f01-lisp-source'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			const dto = await getWorkflowViaApi(page, workflowId);
			expect(typeof dto.lispSource).toBe('string');
			const apiSource = dto.lispSource as string;
			expect(apiSource).toContain('(ns e2e.studio-smoke');
			expect(apiSource).toContain('(defn- format-tag');
			expect(apiSource).toContain('(defn run');

			await setViewMode(page, 'Split');
			const cmText = await getCodeMirrorText(page);
			expect(cmText).toContain('(ns e2e.studio-smoke');
			expect(cmText).toContain('(defn- format-tag');
			expect(cmText).toContain('^{:id "mark-processed"} (wf/set-state {:stage "processed"})');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

test.describe('F01 · Create & Open DSL 4.0 Workflow — Tier 2', () => {
	test('T2-F01-01: Unknown workflow ID shows 404 not-found state with back link', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page, {
			allowConsolePatterns: [/status of 404\b|404 \(Not Found\)/i]
		});
		try {
			const unknownId = `00000000-0000-4000-8000-000000000000`;
			const path = `/workflows/${unknownId}/edit`;
			await navigateKeepingSession(page, path);
			await page.waitForFunction(
				() => document.querySelectorAll('[aria-busy="true"]').length === 0
			);

			await expect(page.getByText(/not found|doesn.?t exist|missing/i).first()).toBeVisible();
			await expect(
				page.getByRole('link', { name: /back|overview|home|workflows/i }).first()
			).toBeVisible();
			await expect(page.getByTestId('studio-canvas')).toHaveCount(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
		}
	});

	test('T2-F01-02: Malformed or empty initial lispSource loads resiliently and recovers on fix', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page, {
			allowConsolePatterns: [/status of 400\b|400 \(Bad Request\)/i]
		});
		let workflowId = '';
		try {
			await bootstrapAppOrigin(page);
			const wfName = uniqueName('f01-malformed-init');
			const created = await createEmptyWorkflowViaApi(page, {
				name: wfName,
				description: 'Malformed init resilience'
			});
			expect(created.id).toBeTruthy();
			workflowId = created.id;

			// Try seeding malformed initial lispSource; if server rejects invalid syntax at update,
			// fall back to opening the un-updated/empty workflow directly.
			const updatedMalformed = await tryUpdateLispSourceViaApi(
				page,
				workflowId,
				INVALID_SYNTAX_LISP_SOURCE
			);

			await openStudio(page, `/workflows/${encodeURIComponent(workflowId)}/edit`);
			await expect(page.getByTestId('studio-workspace')).toBeVisible();

			if (updatedMalformed) {
				await expect(page.getByTestId('studio-syntax-paused-banner')).toBeVisible();
			}

			await setViewMode(page, 'Split');
			await replaceCodeMirrorText(page, MINIMAL_SINGLE_EXPR_LISP_SOURCE);
			await expect(page.getByTestId('studio-node-start')).toBeVisible();
			await expect(canvasNodeById(page, 'log-1')).toBeVisible();
			await expect(page.getByTestId('studio-node-finish')).toBeVisible();
			await expect(page.getByTestId('studio-syntax-paused-banner')).toHaveCount(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F01-03: Viewer RBAC read-only Studio disables mutations', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createLispWorkflowViaApi(page, {
				name: uniqueName('f01-viewer-rbac'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await routePermissions(page, 'viewer');
			await openStudio(page, `/workflows/${encodeURIComponent(workflowId)}/edit`);

			await expect(page.getByTestId('studio-workspace')).toBeVisible();
			await expect(page.getByTestId('studio-canvas')).toBeVisible();
			await expect(page.getByTestId('studio-node-start')).toBeVisible();
			await expect(page.getByRole('button', { name: /^Publish$/ })).toBeDisabled();
			await expect(page.getByRole('button', { name: /^Undo$/ })).toBeDisabled();
			await expect(page.getByRole('button', { name: /^Redo$/ })).toBeDisabled();
			const menu = await openStudioMoreMenu(page);
			await expect(menu.getByRole('menuitem', { name: 'Format' })).toBeDisabled();
			await closeStudioMoreMenu(page);

			const insertButtons = page
				.getByTestId('studio-canvas')
				.getByRole('button', { name: /Insert step/i });
			const insertCount = await insertButtons.count();
			for (let i = 0; i < insertCount; i++) {
				const btn = insertButtons.nth(i);
				if (await btn.isVisible()) {
					await expect(btn).toBeDisabled();
				}
			}

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F01-04: 500 workflow load error recovery', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page, {
			allowConsolePatterns: [/status of 500\b|500 \(Internal Server Error\)/i]
		});
		let workflowId = '';
		try {
			const created = await createLispWorkflowViaApi(page, {
				name: uniqueName('f01-500-recovery'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await interceptApiStatus(page, `/api/runtime/workflows/${workflowId}`, 500);
			await navigateKeepingSession(page, `/workflows/${encodeURIComponent(workflowId)}/edit`);
			await page.waitForFunction(
				() => document.querySelectorAll('[aria-busy="true"]').length === 0
			);

			const retryBtn = page.getByRole('button', { name: /retry|try again/i }).first();
			const alertBox = page.getByRole('alert').first();
			await retryBtn.or(alertBox).first().waitFor({ state: 'visible' });

			await clearApiIntercepts(page);
			if ((await retryBtn.count()) > 0 && (await retryBtn.isVisible())) {
				await retryBtn.click();
			} else {
				await page.reload();
			}
			await waitForStudioReady(page);
			await expect(page.getByTestId('studio-canvas')).toBeVisible();
			await expect(page.getByTestId('studio-node-start')).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F01-05: Clean browser reload preserves route and workflow graph', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f01-clean-reload'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await expect(canvasNodeById(page, 'log-total')).toBeVisible();
			await reloadStudio(page);

			await expect(page).toHaveURL(new RegExp(`/workflows/${workflowId}`));
			await expect(page.getByTestId('studio-workspace')).toBeVisible();
			await expect(page.getByTestId('studio-node-start')).toBeVisible();
			await expect(canvasNodeById(page, 'log-total')).toBeVisible();
			await expect(page.getByTestId('studio-node-finish')).toBeVisible();
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

// ============================================================================
// F02 — Structured Auto-Layout Canvas & Containers
// ============================================================================

test.describe('F02 · Structured Auto-Layout Canvas & Containers — Tier 1', () => {
	test('T1-F02-01: Deterministic bottom-up layout with zero node overlaps', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-layout-nonoverlap'),
				lispSource: CONTAINERS_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await assertNoNodeOverlap(canvasNodes(page));

			const startBox = await boxOf(page.getByTestId('studio-node-start'));
			const finishBox = await boxOf(page.getByTestId('studio-node-finish'));
			expect(startBox.y + startBox.height).toBeLessThan(finishBox.y);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F02-02: If, Cond, and Case render side-by-side branch columns and MergeNode below tallest arm', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-branches-merge'),
				lispSource: CONTAINERS_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			const canvas = page.getByTestId('studio-canvas');
			const branchHeaders = canvas.getByTestId('studio-node-branch-header');
			const merges = canvas.getByTestId('studio-node-merge');

			expect(await branchHeaders.count()).toBeGreaterThanOrEqual(3);
			expect(await merges.count()).toBeGreaterThanOrEqual(1);

			// Verify case's "abort" branch step sits below the case branch header and alongside sibling arms.
			const caseHeader = canvas.locator('[data-node-kind="Case"]').first();
			// The case's own If is the last one: a loop projects an If of its own earlier on.
			const ifHeader = canvas.locator('[data-node-kind="If"]').last();
			const abortFail = failCard(page, 'Abort the run');
			await expect(caseHeader).toBeVisible();
			await expect(ifHeader).toBeVisible();
			await expect(abortFail).toBeVisible();

			const caseBox = await boxOf(caseHeader);
			const ifBox = await boxOf(ifHeader);
			const abortBox = await boxOf(abortFail);

			expect(ifBox.y).toBeGreaterThan(caseBox.y);
			expect(abortBox.y).toBeGreaterThan(caseBox.y);
			// Sibling arms (`if` vs `abort-fail`) occupy separated horizontal columns.
			expect(
				ifBox.x + ifBox.width <= abortBox.x + 1 || abortBox.x + abortBox.width <= ifBox.x + 1
			).toBe(true);

			// The case's MergeNode sits below the tallest arm of its branch (a loop's own If/Merge
			// may come earlier in the source, so look for one below the case header).
			const mergeYs = await Promise.all((await merges.all()).map(async (m) => (await boxOf(m)).y));
			expect(Math.max(...mergeYs)).toBeGreaterThan(caseBox.y);

			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F02-03: a group of futures renders ContainerBoxNode with side-by-side branch columns and JoinBarNode', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-parallel'),
				lispSource: CONTAINERS_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			const canvas = page.getByTestId('studio-canvas');
			const parallelBoxNode = canvas.locator('[data-node-kind="Parallel"]').first();
			await expect(parallelBoxNode).toBeVisible();
			await expect(parallelBoxNode).toContainText(/At the same time/i);

			const parLogA = canvasNodeById(page, 'par-log-a');
			const parDelayB = canvasNodeById(page, 'par-delay-b');
			await expect(parLogA).toBeVisible();
			await expect(parDelayB).toBeVisible();

			const containerBox = await boxOf(parallelBoxNode);
			const boxA = await boxOf(parLogA);
			const boxB = await boxOf(parDelayB);

			expect(isBoxInside(boxA, containerBox)).toBe(true);
			expect(isBoxInside(boxB, containerBox)).toBe(true);
			expect(boxA.x + boxA.width <= boxB.x + 1 || boxB.x + boxB.width <= boxA.x + 1).toBe(true);

			// Join bar / merge inside or at bottom of Parallel sits below both parallel branch steps.
			const joinNodes = parallelBoxNode
				.getByTestId('studio-node-merge')
				.or(canvas.locator('[data-node-kind="Merge"]'));
			expect(await joinNodes.count()).toBeGreaterThanOrEqual(1);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F02-04: wf/try renders primary Try spine and Catch rail', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-try-catch'),
				lispSource: CONTAINERS_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			const canvas = page.getByTestId('studio-canvas');
			const tryContainer = canvas.locator('[data-node-kind="Try"]').first();
			await expect(tryContainer).toBeVisible();

			const tryLog = canvasNodeById(page, 'try-log');
			const catchTransient = canvasNodeById(page, 'catch-transient');
			const catchFatal = failCard(page, 'Fatal container error');

			await expect(tryLog).toBeVisible();
			await expect(catchTransient).toBeVisible();
			await expect(catchFatal).toBeVisible();

			const tryBox = await boxOf(tryContainer);
			expect(isBoxInside(await boxOf(tryLog), tryBox)).toBe(true);
			expect(isBoxInside(await boxOf(catchTransient), tryBox)).toBe(true);
			expect(isBoxInside(await boxOf(catchFatal), tryBox)).toBe(true);
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F02-05: wf/wait-for-signal with :on-wait renders wait card and :on-wait side frame', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-wait-for-signal'),
				lispSource: CONTAINERS_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			const waitGate = canvasNodeById(page, 'approval-gate');
			const onWaitLog = canvasNodeById(page, 'on-wait-log');

			await expect(waitGate).toBeVisible();
			await expect(onWaitLog).toBeVisible();
			await expect(page.getByTestId('studio-canvas')).toContainText(/Before waiting/i);
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

test.describe('F02 · Structured Auto-Layout Canvas & Containers — Tier 2', () => {
	test('T2-F02-01: a mapv split collapse/expand renders "N steps" summary card and persists in layoutSidecar', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-split-collapse'),
				lispSource: CONTAINERS_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			const splitContainer = canvasNodeById(page, 'split-items');
			const splitChild = canvasNodeById(page, 'split-log');
			await expect(splitContainer).toBeVisible();
			await expect(splitChild).toBeVisible();

			const toggleBtn = splitContainer.getByRole('button', { name: /collapse|expand/i }).first();
			await toggleBtn.click();

			await expect(splitChild).toBeHidden();
			await expect(splitContainer).toContainText(/\b\d+\s+steps?\b/i);
			await assertNoNodeOverlap(canvasNodes(page));

			// Collapsing is a layout change: Cmd/Ctrl+S saves it with the draft's sidecar.
			await clickSave(page);
			const stored = await getWorkflowSourceViaApi(page, workflowId);
			expect(stored.layoutSidecarJson).toBeTruthy();
			expect(JSON.stringify(stored.layoutSidecarJson)).toContain('split-items');

			await reloadStudio(page);
			await expect(canvasNodeById(page, 'split-log')).toBeHidden();
			await expect(canvasNodeById(page, 'split-items')).toContainText(/\b\d+\s+steps?\b/i);

			await canvasNodeById(page, 'split-items')
				.getByRole('button', { name: /collapse|expand/i })
				.first()
				.click();
			await expect(canvasNodeById(page, 'split-log')).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F02-02: a loop collapse/expand toggles "N steps" summary card and children visibility', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-while-collapse'),
				lispSource: CONTAINERS_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			const whileContainer = canvasNodeById(page, 'poll-loop');
			const whileChild = canvasNodeById(page, 'while-delay');
			await expect(whileContainer).toBeVisible();
			await expect(whileChild).toBeVisible();

			const toggleBtn = whileContainer.getByRole('button', { name: /collapse|expand/i }).first();
			await toggleBtn.click();

			await expect(whileChild).toBeHidden();
			await expect(whileContainer).toContainText(/\b\d+\s+steps?\b/i);
			await assertNoNodeOverlap(canvasNodes(page));

			await toggleBtn.click();
			await expect(whileChild).toBeVisible();
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F02-03: nodesDraggable=false keeps non-note step node position unchanged after drag attempt', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-non-draggable'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			const stepNode = canvasNodeById(page, 'log-total');
			const boxBefore = await boxOf(stepNode);

			const cx = boxBefore.x + boxBefore.width / 2;
			const cy = boxBefore.y + boxBefore.height / 2;
			await page.mouse.move(cx, cy);
			await page.mouse.down();
			await page.mouse.move(cx + 120, cy + 80, { steps: 6 });
			await page.mouse.up();

			const boxAfter = await boxOf(stepNode);
			expect(Math.abs(boxAfter.x - boxBefore.x)).toBeLessThanOrEqual(2);
			expect(Math.abs(boxAfter.y - boxBefore.y)).toBeLessThanOrEqual(2);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F02-04: nodesConnectable=false prevents manual handle wiring between nodes', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-non-connectable'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Split');
			const sourceBefore = await getCodeMirrorText(page);
			const edgeCountBefore = await page
				.getByTestId('studio-canvas')
				.getByTestId('studio-edge-plus')
				.count();

			const fromBox = await boxOf(canvasNodeById(page, 'log-total'));
			const toBox = await boxOf(canvasNodeById(page, 'mark-processed'));
			await page.mouse.move(fromBox.x + fromBox.width / 2, fromBox.y + fromBox.height - 2);
			await page.mouse.down();
			await page.mouse.move(toBox.x + toBox.width / 2, toBox.y + 2, { steps: 6 });
			await page.mouse.up();

			await expect(
				page.getByTestId('studio-canvas').locator('.svelte-flow__connectionline')
			).toHaveCount(0);
			const edgeCountAfter = await page
				.getByTestId('studio-canvas')
				.getByTestId('studio-edge-plus')
				.count();
			expect(edgeCountAfter).toBe(edgeCountBefore);
			expect(await getCodeMirrorText(page)).toBe(sourceBefore);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F02-05: Zoom and Fit View controls preserve zero node overlaps', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-zoom-fit'),
				lispSource: CONTAINERS_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			const canvas = page.getByTestId('studio-canvas');
			const zoomIn = canvas.getByRole('button', { name: /zoom in/i });
			const zoomOut = canvas.getByRole('button', { name: /zoom out/i });
			const fitView = canvas.getByTestId('studio-zoom-fit');

			await zoomIn.click();
			await zoomIn.click();
			await assertNoNodeOverlap(canvasNodes(page));

			await zoomOut.click();
			await assertNoNodeOverlap(canvasNodes(page));

			await fitView.click();
			await expect(page.getByTestId('studio-node-start')).toBeVisible();
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

test.describe('F02 · Canvas viewport is not an edit', () => {
	test('T2-F02-06: panning and zooming the canvas does not start a draft', async ({ page }) => {
		// BUG: LispStudioState.setViewport() sets `dirty = true` for every viewport change after the
		// first, so panning/zooming flips the header to "Editing draft of vN · no changes" and shows
		// "Discard draft", although nothing was edited (and autosave never runs for it).
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f02-pan-not-edit'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			const zoomOut = page.getByTestId('studio-canvas').getByRole('button', { name: /zoom out/i });
			await zoomOut.click();
			await zoomOut.click();
			const box = await boxOf(page.getByTestId('studio-canvas'));
			await page.mouse.move(box.x + 30, box.y + 30);
			await page.mouse.down();
			await page.mouse.move(box.x + 200, box.y + 200, { steps: 5 });
			await page.mouse.up();

			await expect(studioStateText(page)).toContainText(/^Live/);
			await expect(page.getByRole('button', { name: 'Discard draft' })).toHaveCount(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

// ============================================================================
// F03 — Step notes (sidecar sticky notes were dropped: a note is the comment above its step in
// the source, written in the panel's Note field and drawn beside its step on the canvas)
// ============================================================================

test.describe('F03 · Step Notes & LayoutSidecar Persistence — Tier 1', () => {
	test('T1-F03-01: Add a note to a step from the panel', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-add-note'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await expect(noteCards(page)).toHaveCount(0);
			await setStepNote(page, 'log-total', 'Check the total with finance');
			await expect(noteCards(page)).toHaveCount(1);
			await expect(noteCards(page).first()).toBeVisible();
			await expect(noteCards(page).first()).toHaveAttribute('data-note-for', 'log-total');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F03-02: Edit note text updates canvas annotation', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-edit-note'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setStepNote(page, 'log-total', 'First draft of the note');
			await expect(noteCards(page).first()).toContainText('First draft of the note');
			await setStepNote(page, 'log-total', 'Verify tax rate with finance');
			await expect(noteCards(page)).toHaveCount(1);
			await expect(noteCards(page).first()).toContainText('Verify tax rate with finance');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F03-03: A note sits beside its step, tethered to it', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-note-beside'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setStepNote(page, 'log-total', 'Tethered to its step');
			const note = noteCards(page).first();
			const noteBox = await boxOf(note);
			const stepBox = await boxOf(canvasNodeById(page, 'log-total'));
			expect(noteBox.x).toBeGreaterThanOrEqual(stepBox.x + stepBox.width - 1);
			expect(Math.abs(noteBox.y - stepBox.y)).toBeLessThanOrEqual(2);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F03-03b: Clicking a note selects the step it annotates', async ({ page }) => {
		// BUG: NoteCard.svelte says "Clicking it selects the node it annotates" (and layout.ts
		// makes note cards selectable, resolving them to their node), but studio-canvas.css sets
		// `pointer-events: none` on `.svelte-flow__node-noteCard`, so the pane takes the click
		// (and its hover title never shows).
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-note-click'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setStepNote(page, 'log-total', 'Click me');
			await page.getByTestId('studio-canvas').getByTestId('studio-node-start').click();
			await expect(page.getByTestId('inspector-heading')).not.toContainText('Log total');
			await noteCards(page).first().click();
			await expect(page.getByTestId('inspector-heading')).toContainText('Log total');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F03-04: The note is saved with the draft and reloads', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-persist-note'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setStepNote(page, 'log-total', 'Persisted note');
			await expectDraftSaved(page);
			const stored = await getWorkflowSourceViaApi(page, workflowId);
			expect(stored.source).toContain('Persisted note');

			await reloadStudio(page);
			const reloadedNote = noteCards(page).first();
			await expect(reloadedNote).toBeVisible();
			await expect(reloadedNote).toContainText('Persisted note');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F03-05: Zooming leaves lispSource unchanged; a note is a comment in it', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-lisp-unchanged'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Split');
			const codeBefore = await getCodeMirrorText(page);

			await page
				.getByTestId('studio-canvas')
				.getByRole('button', { name: /zoom out/i })
				.click();
			expect(await getCodeMirrorText(page)).toBe(codeBefore);
			// Zooming is not an edit: no draft is started.
			await expect(studioStateText(page)).toContainText(/^Live/);
			await expect(page.getByRole('button', { name: 'Discard draft' })).toHaveCount(0);

			await setStepNote(page, 'log-total', 'Visual note only');
			await expectDraftSaved(page);
			const code = await getCodeMirrorText(page);
			expect(code).toMatch(/;+\s*Visual note only/);
			// Only the comment was added: the code is otherwise the same.
			expect(code.replace(/^\s*;+\s*Visual note only\s*\n/m, '')).toBe(codeBefore);
			const stored = await getWorkflowSourceViaApi(page, workflowId);
			expect(stored.source).toContain('(ns e2e.studio-smoke');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

test.describe('F03 · Step Notes & LayoutSidecar Persistence — Tier 2', () => {
	test('T2-F03-01: Loading workflow with layoutSidecar: null renders valid deterministic layout', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-null-sidecar'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await expect(page.getByTestId('studio-node-start')).toBeVisible();
			await expect(canvasNodeById(page, 'log-total')).toBeVisible();
			await expect(canvasNodeById(page, 'mark-processed')).toBeVisible();
			await expect(page.getByTestId('studio-node-finish')).toBeVisible();
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F03-02: Stale or orphaned layoutSidecar keys are pruned cleanly on save', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-prune-orphaned'),
				lispSource: SMOKE_LISP_SOURCE,
				layoutSidecar: {
					schemaVersion: 1,
					nodes: {
						'stale-missing-container-xyz': { position: { x: 0, y: 0 }, collapsed: true }
					},
					viewport: { x: 0, y: 0, zoom: 1 }
				}
			});
			workflowId = created.id;

			await expect(page.getByTestId('studio-node-start')).toBeVisible();
			await assertNoNodeOverlap(canvasNodes(page));

			// Any edit saves the draft with a pruned sidecar.
			await setStepNote(page, 'log-total', 'Triggers a save');
			await expectDraftSaved(page);

			const stored = await getWorkflowSourceViaApi(page, workflowId);
			expect(JSON.stringify(stored.layoutSidecarJson ?? {})).not.toContain(
				'stale-missing-container-xyz'
			);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F03-03: Dragging a note does not move it away from its step', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-note-does-not-move-steps'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setStepNote(page, 'log-total', 'Try to drag me');
			const stepNode = canvasNodeById(page, 'log-total');
			const stepBoxBefore = await boxOf(stepNode);
			const note = noteCards(page).first();
			const noteBox = await boxOf(note);

			await page.mouse.move(noteBox.x + noteBox.width / 2, noteBox.y + 10);
			await page.mouse.down();
			await page.mouse.move(noteBox.x + noteBox.width / 2 + 160, noteBox.y + 100, { steps: 6 });
			await page.mouse.up();

			// Notes are not draggable: the drag pans the canvas, and the note stays where it was
			// beside its step (the same offset from it).
			const stepBoxAfter = await boxOf(stepNode);
			const noteBoxAfter = await boxOf(note);
			expect(
				Math.abs(noteBoxAfter.x - stepBoxAfter.x - (noteBox.x - stepBoxBefore.x))
			).toBeLessThanOrEqual(2);
			expect(
				Math.abs(noteBoxAfter.y - stepBoxAfter.y - (noteBox.y - stepBoxBefore.y))
			).toBeLessThanOrEqual(2);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F03-04: Removing a note removes it from canvas and the saved source', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-delete-note'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setStepNote(page, 'log-total', 'Temporary note to delete');
			await expect(noteCards(page)).toHaveCount(1);
			await expectDraftSaved(page);

			const saved = waitForSourceSave(page, workflowId);
			await page
				.getByTestId('studio-inspector')
				.getByRole('button', { name: 'Remove note' })
				.click();
			await expect(noteCards(page)).toHaveCount(0);
			await saved;

			await reloadStudio(page);
			await expect(noteCards(page)).toHaveCount(0);

			const stored = await getWorkflowSourceViaApi(page, workflowId);
			expect(stored.source).not.toContain('Temporary note to delete');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F03-05: An empty note adds nothing and reloads cleanly without errors', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f03-empty-note'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setStepNote(page, 'log-total', '');
			await expect(noteCards(page)).toHaveCount(0);
			await expect(studioStateText(page)).toContainText(/^Live/);

			await reloadStudio(page);
			await expect(page.getByTestId('studio-workspace')).toBeVisible();
			await expect(noteCards(page)).toHaveCount(0);
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

// ============================================================================
// F04 — Pure let BindingChipNode & Show bindings Toggle
// ============================================================================

test.describe('F04 · Pure let BindingChipNode & Show bindings Toggle — Tier 1', () => {
	test('T1-F04-01: Show bindings ON renders studio-node-binding chips for tag, tax, total', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-chips-on'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await toggleShowBindings(page, true);
			const chips = page.getByTestId('studio-canvas').getByTestId('studio-node-binding');
			await expect(chips.filter({ hasText: 'tag' }).first()).toBeVisible();
			await expect(chips.filter({ hasText: 'tax' }).first()).toBeVisible();
			await expect(chips.filter({ hasText: 'total' }).first()).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F04-02: BindingChipNode displays both binding name and expression preview', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-chip-preview'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await toggleShowBindings(page, true);
			const chips = page.getByTestId('studio-canvas').getByTestId('studio-node-binding');
			const taxChip = chips.filter({ hasText: 'tax' }).first();
			const totalChip = chips.filter({ hasText: 'total' }).first();

			// Chips are in words: the name, then what the value is worked out from.
			await expect(taxChip.getByTestId('studio-node-name')).toHaveText('Tax');
			await expect(taxChip).toContainText('From amount, taxRate');
			await expect(totalChip.getByTestId('studio-node-name')).toHaveText('Total');
			await expect(totalChip).toContainText('From amount, tax');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F04-03: Show bindings OFF hides BindingChipNodes and shows +N transforms pill', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-chips-off'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await toggleShowBindings(page, true);
			expect(
				await page.getByTestId('studio-canvas').getByTestId('studio-node-binding').count()
			).toBeGreaterThanOrEqual(3);

			await toggleShowBindings(page, false);
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-binding')
			).toHaveCount(0);
			const pill = page
				.getByTestId('studio-canvas')
				.getByTestId('studio-collapsed-bindings')
				.first();
			await expect(pill).toBeVisible();
			await expect(pill).toContainText(/\+\d+\s+transforms?/i);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F04-04: Clicking +N transforms pill opens popover listing collapsed transforms', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-collapsed-popover'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await toggleShowBindings(page, false);
			const pill = page
				.getByTestId('studio-canvas')
				.getByTestId('studio-collapsed-bindings')
				.first();
			await pill.click();

			const popover = page.getByTestId('studio-collapsed-bindings-popover');
			await expect(popover).toBeVisible();
			await expect(popover).toContainText('tag');
			await expect(popover).toContainText('tax');
			await expect(popover).toContainText('total');

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F04-05: Toggling Show bindings back ON restores BindingChipNodes', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-restore-chips'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await toggleShowBindings(page, false);
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-binding')
			).toHaveCount(0);

			await toggleShowBindings(page, true);
			const chips = page.getByTestId('studio-canvas').getByTestId('studio-node-binding');
			expect(await chips.count()).toBeGreaterThanOrEqual(3);
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-collapsed-bindings')
			).toHaveCount(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

test.describe('F04 · Pure let BindingChipNode & Show bindings Toggle — Tier 2', () => {
	test('T2-F04-01: Zero node overlap with Show bindings both ON and OFF', async ({ page }) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-nonoverlap-both'),
				lispSource: DATAFLOW_SHADOWING_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			await assertNoNodeOverlap(canvasNodes(page));

			await toggleShowBindings(page, false);
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F04-02: Toggling Show bindings does not mutate lispSource or mark workflow dirty', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-no-dirty'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Split');
			const codeBefore = await getCodeMirrorText(page);
			await expect(studioStateText(page)).toContainText(/^Live/);

			await toggleShowBindings(page, false);
			await toggleShowBindings(page, true);
			await toggleShowBindings(page, false);

			expect(await getCodeMirrorText(page)).toBe(codeBefore);
			// Not an edit: the header still says Live, with no draft to discard.
			await expect(studioStateText(page)).toContainText(/^Live/);
			await expect(page.getByRole('button', { name: 'Discard draft' })).toHaveCount(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F04-03: let destructuring ({:keys [a b]}, [head & tail]) projects cleanly', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-destructuring'),
				lispSource: DATAFLOW_SHADOWING_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			const chips = page.getByTestId('studio-canvas').getByTestId('studio-node-binding');
			await expect(chips.filter({ hasText: /\ba\b|From payload/i }).first()).toBeVisible();
			await expect(chips.filter({ hasText: /head|From items/i }).first()).toBeVisible();
			await assertNoNodeOverlap(canvasNodes(page));

			await toggleShowBindings(page, false);
			await expect(chips).toHaveCount(0);
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-collapsed-bindings').first()
			).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F04-04: Toggling Show bindings rapidly preserves step selection and clean layout', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-rapid-toggle'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await selectCanvasNode(page, 'log-total');
			await expect(page.getByTestId('studio-inspector')).toBeVisible();

			await toggleShowBindings(page, false);
			await toggleShowBindings(page, true);
			await toggleShowBindings(page, false);
			await toggleShowBindings(page, true);

			await expect(page.getByTestId('studio-inspector')).toBeVisible();
			await expect(canvasNodeById(page, 'log-total')).toBeVisible();
			await assertNoNodeOverlap(canvasNodes(page));

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F04-05: Show bindings state is reflected on toolbar switch aria-checked', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f04-aria-checked'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			// Show bindings is a checkbox item in the header's ⋯ menu.
			const menu = await openStudioMoreMenu(page);
			const sw = menu.getByRole('menuitemcheckbox', { name: /Show bindings/i });
			await expect(sw).toHaveAttribute('aria-checked', 'true');

			await sw.click();
			await expect(sw).toHaveAttribute('aria-checked', 'false');
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-binding')
			).toHaveCount(0);

			await sw.click();
			await expect(sw).toHaveAttribute('aria-checked', 'true');
			await closeStudioMoreMenu(page);
			expect(
				await page.getByTestId('studio-canvas').getByTestId('studio-node-binding').count()
			).toBeGreaterThanOrEqual(3);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

// ============================================================================
// F05 — Data-Flow Visibility Overlay
// ============================================================================

test.describe('F05 · Data-Flow Visibility Overlay — Tier 1', () => {
	test('T1-F05-01: Hovering producer node illuminates downstream data-flow edges', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-hover-producer'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			await toggleDataFlow(page, false);

			const totalChip = page
				.getByTestId('studio-canvas')
				.getByTestId('studio-node-binding')
				.filter({ hasText: 'total' })
				.first();
			const totalId = await requireNodeId(totalChip);
			await hoverCanvasNode(page, totalId);

			const downstream = page
				.getByTestId('studio-canvas')
				.locator('[data-testid="studio-edge-dataflow"][data-direction="downstream"]');
			await expect(downstream.first()).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F05-02: Hovering consumer node illuminates upstream data-flow edges', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-hover-consumer'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			await toggleDataFlow(page, false);

			await hoverCanvasNode(page, 'log-total');

			const upstream = page
				.getByTestId('studio-canvas')
				.locator('[data-testid="studio-edge-dataflow"][data-direction="upstream"]');
			await expect(upstream.first()).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F05-03: Selecting a node activates data-flow edges and dims non-participating nodes', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-select-dims'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			await toggleDataFlow(page, false);

			await selectCanvasNode(page, 'log-total');

			const dataFlowEdges = page.getByTestId('studio-canvas').getByTestId('studio-edge-dataflow');
			await expect(dataFlowEdges.first()).toBeVisible();

			const selectedOpacity = await canvasNodeById(page, 'log-total').evaluate((el) =>
				Number.parseFloat(getComputedStyle(el).opacity)
			);
			const unrelatedOpacity = await canvasNodeById(page, 'mark-processed').evaluate((el) =>
				Number.parseFloat(getComputedStyle(el).opacity)
			);
			expect(selectedOpacity).toBe(1);
			expect(unrelatedOpacity).toBeLessThan(1);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F05-04: selecting a step reveals its whole data-flow web (no persistent switch)', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-persistent-toggle'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			await toggleDataFlow(page, false);

			await page.mouse.move(5, 5);
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-edge-dataflow')
			).toHaveCount(0);

			// Data flow is drawn only for the selected (or hovered) step: all its producers and
			// consumers at once.
			await selectCanvasNode(page, 'total');
			await expect
				.poll(() => page.getByTestId('studio-canvas').getByTestId('studio-edge-dataflow').count())
				.toBeGreaterThan(1);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T1-F05-05: Clicking inspector-lineage-chip jumps selection to producer/consumer node', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-lineage-jump'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			await selectCanvasNode(page, 'log-total');

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();

			const producerChip = inspector
				.locator('[data-testid="inspector-lineage-chip"][data-lineage-direction="producer"]')
				.first();
			await expect(producerChip).toBeVisible();
			const targetNodeId = await producerChip.getAttribute('data-target-node-id');
			expect(targetNodeId).toBeTruthy();

			await producerChip.click();
			await expect(inspector).toBeVisible();
			if (targetNodeId) {
				await expect(canvasNodeById(page, targetNodeId)).toBeVisible();
			}

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});

test.describe('F05 · Data-Flow Visibility Overlay — Tier 2', () => {
	test('T2-F05-01: Show bindings OFF renders transitive data-flow arcs (data-transitive="true")', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-transitive'),
				lispSource: DATAFLOW_SHADOWING_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, false);
			// With bindings hidden, a step's data flow runs through them: transitive arcs.
			await selectCanvasNode(page, 'df-set-state');

			const transitiveEdges = page
				.getByTestId('studio-canvas')
				.locator('[data-testid="studio-edge-dataflow"][data-transitive="true"]');
			await expect(transitiveEdges.first()).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F05-02: wf/get-state renders a data-flow edge to what reads its value', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-state-flow'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleDataFlow(page, true);

			const getStateNode = page
				.getByTestId('studio-canvas')
				.locator('[data-node-kind="GetState"]')
				.first();
			const getStateId = await requireNodeId(getStateNode);
			await selectCanvasNode(page, getStateId);

			// Since runtara 14.0.1 the projection has no state arcs (`wf/set-state` -> `wf/get-state`):
			// the state read is a step whose value flows to what reads it.
			const readArc = page
				.getByTestId('studio-canvas')
				.locator(`[data-testid="studio-edge-dataflow"][data-from-node="${getStateId}"]`);
			await expect(readArc.first()).toBeVisible();

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F05-03: Lexical shadowing attributes consumer read to inner x rather than outer x', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-lexical-shadowing'),
				lispSource: DATAFLOW_SHADOWING_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			await toggleDataFlow(page, false);

			const xChips = page
				.getByTestId('studio-canvas')
				.getByTestId('studio-node-binding')
				.filter({ hasText: /\bx\b/i });
			const chipCount = await xChips.count();
			expect(chipCount).toBeGreaterThanOrEqual(2);

			const xItems: Array<{ id: string; y: number }> = [];
			for (let i = 0; i < chipCount; i++) {
				const chip = xChips.nth(i);
				const text = (await chip.textContent()) ?? '';
				if (!/^\s*x\b/i.test(text)) continue;
				const id = await requireNodeId(chip);
				const box = await boxOf(chip);
				xItems.push({ id, y: box.y });
			}
			expect(xItems.length).toBeGreaterThanOrEqual(2);
			xItems.sort((a, b) => a.y - b.y);
			const outerXId = xItems[0].id;
			const innerXId = xItems[xItems.length - 1].id;
			expect(innerXId).not.toBe(outerXId);

			await selectCanvasNode(page, 'df-set-state');

			const innerEdge = page
				.getByTestId('studio-canvas')
				.locator(
					`[data-testid="studio-edge-dataflow"][data-from-node="${innerXId}"][data-to-node="df-set-state"]`
				);
			const outerEdge = page
				.getByTestId('studio-canvas')
				.locator(
					`[data-testid="studio-edge-dataflow"][data-from-node="${outerXId}"][data-to-node="df-set-state"]`
				);
			await expect(innerEdge.first()).toBeVisible();
			await expect(outerEdge).toHaveCount(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F05-04: (:a res) on a group of futures reads from the group, not from either branch', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-parallel-attribution'),
				lispSource: DATAFLOW_SHADOWING_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleShowBindings(page, true);
			await toggleDataFlow(page, true);

			const aOutChip = page
				.getByTestId('studio-canvas')
				.locator('[data-testid="studio-node-binding"][data-node-id="a-out"]')
				.first();
			const aOutId = await requireNodeId(aOutChip);
			await selectCanvasNode(page, aOutId);

			// Only a direct `@a` read is a branch's; `(:a res)` reads the group's joined value.
			const parallelId = await requireNodeId(
				page.getByTestId('studio-canvas').locator('[data-node-kind="Parallel"]').first()
			);
			const fromGroup = page
				.getByTestId('studio-canvas')
				.locator(
					`[data-testid="studio-edge-dataflow"][data-from-node="${parallelId}"][data-to-node="${aOutId}"]`
				);
			const fromBranchB = page
				.getByTestId('studio-canvas')
				.locator(
					`[data-testid="studio-edge-dataflow"][data-from-node="df-log-b"][data-to-node="${aOutId}"]`
				);

			await expect(fromGroup.first()).toBeVisible();
			await expect(fromBranchB).toHaveCount(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});

	test('T2-F05-05: Unhovering and deselecting when Data-Flow switch is OFF clears active arcs', async ({
		page
	}) => {
		const { errors, dispose } = attachErrorListeners(page);
		let workflowId = '';
		try {
			const created = await createAndOpenLispWorkflow(page, {
				name: uniqueName('f05-clear-overlay'),
				lispSource: SMOKE_LISP_SOURCE
			});
			workflowId = created.id;

			await setViewMode(page, 'Flow');
			await toggleDataFlow(page, false);

			await selectCanvasNode(page, 'log-total');
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-edge-dataflow').first()
			).toBeVisible();

			// Clear selection and move pointer off nodes.
			const canvasBox = await boxOf(page.getByTestId('studio-canvas'));
			await page.mouse.click(canvasBox.x + 12, canvasBox.y + 12);
			await page.keyboard.press('Escape');
			await page.mouse.move(5, 5);

			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-edge-dataflow')
			).toHaveCount(0);

			expect(errors).toEqual([]);
		} finally {
			dispose();
			if (workflowId) await deleteWorkflowViaApi(page, workflowId);
		}
	});
});
