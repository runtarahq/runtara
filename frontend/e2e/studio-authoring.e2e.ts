import { expect, test, type Locator, type Page } from '@playwright/test';
import {
	assertNoNodeOverlap,
	attachErrorListeners,
	bootstrapAppOrigin,
	boxOf,
	clearApiIntercepts,
	CONTAINERS_LISP_SOURCE,
	createLispWorkflowViaApi,
	DATAFLOW_SHADOWING_LISP_SOURCE,
	deleteWorkflowViaApi,
	type ErrorListenerOptions,
	getCodeMirrorText,
	getWorkflowViaApi,
	interceptApiStatus,
	INVALID_SYNTAX_LISP_SOURCE,
	apiFetchInPage,
	expectDraftSaved,
	studioStateText,
	unwrapEnvelope,
	waitForSourceSave,
	MINIMAL_SINGLE_EXPR_LISP_SOURCE,
	closeStudioMoreMenu,
	openNodeContextMenu,
	openPanelSection,
	openStudio,
	openStudioMoreMenu,
	pickStep,
	studioMoreAction,
	reloadStudio,
	replaceCodeMirrorText,
	routePermissions,
	selectCanvasNode,
	SEMANTIC_DIAGNOSTIC_LISP_SOURCE,
	setViewMode,
	SMOKE_LISP_SOURCE,
	toggleShowBindings,
	VALIDATION_DIAGNOSTIC_LISP_SOURCE
} from './studio-helpers';

const INDEPENDENT_STEPS_LISP_SOURCE = `(ns e2e.independent-steps
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Independent Steps"})

(defn run [data]
  (let [_ ^{:id "step-a"} (wf/log :info "Alpha step")
        _ ^{:id "step-b"} (wf/delay 50)]
    {:ok true}))
`;

const UNUSED_STEP_LISP_SOURCE = `(ns e2e.unused-step
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Unused Step"})

(defn run [data]
  (let [_ ^{:id "unused-log"} (wf/log :info "Unused")]
    ^{:id "keep-log"} (wf/log :info "Keep me")))
`;

const SOLE_BINDING_LET_LISP_SOURCE = `(ns e2e.sole-binding-let
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Sole Binding Let"})

(defn run [data]
  (let [temp 42]
    ^{:id "log-final"} (wf/log :info "done")))
`;

const PURE_EVAL_LISP_SOURCE = `(ns e2e.pure-eval
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Pure Eval"})

(defn run [data]
  (let [base 10
        doubled (* base 2)]
    ^{:id "log-1"} (wf/log :info (str doubled))))
`;

const PURE_ONLY_NO_WF_REQUIRE_LISP_SOURCE = `(ns e2e.require-auto-import
  (:require [runtara.string :as str]))

(def config
  {:name "E2E Require Auto Import"})

(defn run [data]
  (str/trim (:name data "world")))
`;

async function withLispWorkflow(
	page: Page,
	name: string,
	lispSource: string,
	fn: (workflowId: string) => Promise<void>,
	errorOptions?: ErrorListenerOptions
): Promise<void> {
	const listener = attachErrorListeners(page, errorOptions);
	await bootstrapAppOrigin(page);
	const { id } = await createLispWorkflowViaApi(page, { name, lispSource });
	try {
		await openStudio(page, `/workflows/${encodeURIComponent(id)}/edit`);
		await fn(id);
	} finally {
		// Stop listening first: the studio is still open, and any refetch after the
		// workflow is gone logs a browser 404 that is not the test's doing.
		listener.dispose();
		await deleteWorkflowViaApi(page, id);
	}
	expect(listener.errors).toEqual([]);
}

async function expectShowBindings(page: Page, on: boolean): Promise<void> {
	const menu = await openStudioMoreMenu(page);
	await expect(menu.getByRole('menuitemcheckbox', { name: /Show bindings/i })).toHaveAttribute(
		'aria-checked',
		String(on)
	);
	await closeStudioMoreMenu(page);
}

async function openStepPickerFromEdge(page: Page, edgeIndex = 0): Promise<Locator> {
	const canvas = page.getByTestId('studio-canvas');
	const edge = canvas.getByTestId('studio-edge-plus').nth(edgeIndex);
	await edge.waitFor({ state: 'visible' });
	await edge.hover();
	const insertBtn = edge.getByRole('button', { name: /Insert step/i });
	await insertBtn.click();
	const dialog = page.getByRole('dialog', { name: /Add step|Step picker/i });
	await expect(dialog).toBeVisible();
	return dialog;
}

async function fillFirstVisibleInput(
	container: Locator,
	labelRegex: RegExp,
	value: string
): Promise<boolean> {
	const byLabel = container.getByLabel(labelRegex).first();
	if ((await byLabel.count()) > 0 && (await byLabel.isVisible())) {
		await byLabel.fill(value);
		// The panel has no Apply: what is typed applies when the field is left.
		await byLabel.blur();
		return true;
	}
	return false;
}

// ===========================================================================
// F06 — Visual Step Insertion via `+` (StepPickerDialog & UiEdit::InsertAt)
// ===========================================================================

test.describe('F06 · Visual Step Insertion — Tier 1', () => {
	test('T1-F06-01: clicking + on studio-edge-plus opens Step Picker dialog', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F06-01', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const dialog = await openStepPickerFromEdge(page, 0);
			await expect(dialog.getByRole('option', { name: 'Write to the log' })).toBeVisible();
			await expect(dialog.getByRole('option', { name: 'Wait for a while' })).toBeVisible();
		});
	});

	test('T1-F06-02: inserting wf/log step updates canvas and CodeMirror .clj', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F06-02', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const steps = page.getByTestId('studio-canvas').getByTestId('studio-node-step');
			await expect(steps).toHaveCount(1);

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Write to the log', { Message: 'Inserted audit log' });
			await expect(dialog).toBeHidden();

			await expect(steps).toHaveCount(2);
			await assertNoNodeOverlap(page.getByTestId('studio-canvas').locator('[data-node-id]'));
			const source = await getCodeMirrorText(page);
			expect(source).toContain('wf/log');
			expect(source).toContain('hello');
			await expect(page.getByTestId('studio-syntax-paused-banner')).toHaveCount(0);
		});
	});

	test('T1-F06-03: inserting wf/delay step updates canvas and CodeMirror .clj', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F06-03', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const steps = page.getByTestId('studio-canvas').getByTestId('studio-node-step');
			const beforeCount = await steps.count();

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Wait for a while', { 'How long': '250' });
			await expect(dialog).toBeHidden();

			await expect(steps).toHaveCount(beforeCount + 1);
			const source = await getCodeMirrorText(page);
			expect(source).toContain('wf/delay');
		});
	});

	test('T1-F06-04: inserting pure let binding adds BindingChipNode and updates .clj', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F06-04', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			const bindings = page.getByTestId('studio-canvas').getByTestId('studio-node-binding');
			const beforeCount = await bindings.count();

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Value', { Value: '(* 100 0.05)', 'Name (optional)': 'discount' });
			await expect(dialog).toBeHidden();

			await expect(bindings).toHaveCount(beforeCount + 1);
			await expect(bindings.filter({ hasText: 'discount' })).toHaveCount(1);
			const source = await getCodeMirrorText(page);
			expect(source).toContain('discount');
		});
	});

	test('T1-F06-05: inserting if branch container renders branch header, merge node, and valid .clj', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F06-05', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const canvas = page.getByTestId('studio-canvas');
			await expect(canvas.getByTestId('studio-node-branch-header')).toHaveCount(0);

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Yes / no', { 'Yes when': '(:approved data)' });
			await expect(dialog).toBeHidden();

			await expect(canvas.getByTestId('studio-node-branch-header')).toHaveCount(1);
			await expect(canvas.getByTestId('studio-node-merge')).toHaveCount(1);
			await assertNoNodeOverlap(canvas.locator('[data-node-id]'));
			const source = await getCodeMirrorText(page);
			expect(source).toContain('(if ');
		});
	});
});

test.describe('F06 · Visual Step Insertion — Tier 2', () => {
	test('T2-F06-01: inserting into single-expression body auto-wraps in (let [...] ...)', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F06-01', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const initialSource = await getCodeMirrorText(page);
			expect(initialSource).not.toContain('(let [');

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Wait for a while', { 'How long': '100' });
			await expect(dialog).toBeHidden();

			const updatedSource = await getCodeMirrorText(page);
			expect(updatedSource).toContain('(let [');
			expect(updatedSource).toContain('wf/log');
			expect(updatedSource).toContain('wf/delay');
		});
	});

	test('T2-F06-02: inserting step needing unimported namespace auto-adds (:require ...)', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F06-02', PURE_ONLY_NO_WF_REQUIRE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Wait for a while', { 'How long': '100' });
			await expect(dialog).toBeHidden();

			const updatedSource = await getCodeMirrorText(page);
			expect(updatedSource).toContain('[runtara.string :as str]');
			expect(updatedSource).toContain('[runtara.core :as wf]');
			expect(updatedSource).toContain('wf/delay');
		});
	});

	test('T2-F06-03: invalid binding identifier shows validation error without corrupting .clj', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F06-03', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const initialSource = await getCodeMirrorText(page);

			const dialog = await openStepPickerFromEdge(page, 0);
			await dialog.getByRole('option', { name: 'Value', exact: true }).click();
			await dialog.getByLabel('Name (optional)').fill('123 invalid name');
			await dialog.getByLabel('Value', { exact: true }).fill('(+ 1 2)');
			await dialog.getByRole('button', { name: 'Add step' }).click();

			await expect(dialog).toBeVisible();
			await expect(
				dialog.getByRole('alert').or(dialog.locator('[aria-invalid="true"]')).first()
			).toBeVisible();
			expect(await getCodeMirrorText(page)).toBe(initialSource);
		});
	});

	test('T2-F06-04: canceling Step Picker leaves source and canvas unchanged', async ({ page }) => {
		await withLispWorkflow(page, 'T2-F06-04', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const initialSource = await getCodeMirrorText(page);
			const beforeNodes = await page.getByTestId('studio-canvas').locator('[data-node-id]').count();

			const dialog = await openStepPickerFromEdge(page, 0);
			// The picker has no Cancel: Escape (or a click outside) closes it.
			await page.keyboard.press('Escape');
			await expect(dialog).toBeHidden();

			expect(await getCodeMirrorText(page)).toBe(initialSource);
			await expect(page.getByTestId('studio-canvas').locator('[data-node-id]')).toHaveCount(
				beforeNodes
			);
		});
	});

	test('T2-F06-05: viewer mode hides or disables + insertion buttons', async ({ page }) => {
		const listener = attachErrorListeners(page);
		await bootstrapAppOrigin(page);
		const { id } = await createLispWorkflowViaApi(page, {
			name: 'T2-F06-05',
			lispSource: SMOKE_LISP_SOURCE
		});
		try {
			await routePermissions(page, 'viewer');
			await openStudio(page, `/workflows/${encodeURIComponent(id)}/edit`);
			await expect(page.getByTestId('studio-workspace')).toBeVisible();
			await expect(page.getByTestId('studio-canvas')).toBeVisible();
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-start')
			).toBeVisible();

			const insertButtons = page
				.getByTestId('studio-canvas')
				.getByRole('button', { name: /Insert step/i });
			const count = await insertButtons.count();
			for (let i = 0; i < count; i++) {
				const btn = insertButtons.nth(i);
				const visible = await btn.isVisible();
				if (visible) {
					await expect(btn).toBeDisabled();
				}
			}
			await expect(page.getByRole('dialog', { name: /Add step|Step picker/i })).toHaveCount(0);
			expect(listener.errors).toEqual([]);
		} finally {
			listener.dispose();
			await clearApiIntercepts(page).catch(() => undefined);
			await deleteWorkflowViaApi(page, id);
		}
	});
});

// ===========================================================================
// F07 — Docked Inspector Forms, HelpersDrawer, DataFlowLineage & Pure-Eval
// ===========================================================================

test.describe('F07 · Docked Inspector, Helpers & Pure-Eval — Tier 1', () => {
	test('T1-F07-01: selecting wf/log step allows editing breakpoint and message via Inspector updating .clj', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F07-01', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await selectCanvasNode(page, 'log-total');

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();
			await fillFirstVisibleInput(inspector, /message/i, '"Updated order log"');

			await openPanelSection(page, 'More');
			const breakpointToggle = inspector.getByRole('switch', {
				name: 'Pause here when debugging'
			});
			await expect(breakpointToggle).toBeVisible();
			await breakpointToggle.click();

			const applyBtn = inspector.getByRole('button', { name: /Apply|Save|Update/i }).first();
			if ((await applyBtn.count()) > 0 && (await applyBtn.isVisible())) {
				await applyBtn.click();
			}

			const source = await getCodeMirrorText(page);
			expect(source).toContain('"Updated order log"');
			expect(source).toMatch(/:breakpoint\s+true/);
		});
	});

	test('T1-F07-02: selecting BindingChipNode renders BindingInspectorForm and live pure-eval preview', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F07-02', PURE_EVAL_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			await selectCanvasNode(page, 'doubled');

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();
			const preview = inspector.getByTestId('inspector-pure-eval-preview');
			await expect(preview).toBeVisible();
			await expect(preview).toContainText('20');
		});
	});

	test('T1-F07-03: selecting Start opens WorkflowConfigForm editing :durable / :inputs / :variables', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F07-03', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await page.getByTestId('studio-canvas').getByTestId('studio-node-start').click();

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();
			await expect(inspector).toContainText('orderId');
			// Durable and the settings (:variables) sit under More.
			await openPanelSection(page, 'More');
			await expect(inspector).toContainText('taxRate');

			const durableControl = inspector.getByRole('switch', {
				name: 'Keep progress if the server restarts'
			});
			await expect(durableControl).toBeVisible();
			await durableControl.click();

			const applyBtn = inspector.getByRole('button', { name: /Apply|Save|Update/i }).first();
			if ((await applyBtn.count()) > 0 && (await applyBtn.isVisible())) {
				await applyBtn.click();
			}

			const source = await getCodeMirrorText(page);
			expect(source).toMatch(/:durable\s+false/);
		});
	});

	test('T1-F07-04: opening HelpersDrawer and upserting a (defn- ...) helper updates .clj before defn run', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F07-04', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await studioMoreAction(page, 'Helpers');

			const drawer = page.getByTestId('studio-helpers-drawer');
			await expect(drawer).toBeVisible();
			await expect(drawer).toContainText('format-tag');

			const addBtn = drawer.getByRole('button', { name: /Add helper|New helper/i }).first();
			if ((await addBtn.count()) > 0 && (await addBtn.isVisible())) {
				await addBtn.click();
			}

			await fillFirstVisibleInput(drawer, /name/i, 'apply-discount');
			await fillFirstVisibleInput(drawer, /params|parameters|args/i, '[amount rate]');
			await fillFirstVisibleInput(drawer, /body|expr/i, '(* amount (- 1 rate))');

			await drawer
				.getByRole('button', { name: /Save|Apply|Upsert|Add/i })
				.last()
				.click();

			const source = await getCodeMirrorText(page);
			const helperIdx = source.indexOf('(defn- apply-discount');
			const runIdx = source.indexOf('(defn run');
			expect(helperIdx).toBeGreaterThan(-1);
			expect(runIdx).toBeGreaterThan(helperIdx);
		});
	});

	test('T1-F07-05: clicking inspector-lineage-chip navigates canvas and inspector selection', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F07-05', DATAFLOW_SHADOWING_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			await selectCanvasNode(page, 'y');

			const inspector = page.getByTestId('studio-inspector');
			const producerChip = inspector
				.locator('[data-testid="inspector-lineage-chip"][data-lineage-direction="producer"]')
				.filter({ hasText: 'x' })
				.first();
			await expect(producerChip).toBeVisible();
			const targetId = await producerChip.getAttribute('data-target-node-id');
			expect(targetId).toBeTruthy();

			await producerChip.click();
			await expect(inspector.getByLabel('How it is worked out')).toHaveValue('(+ a b)');
		});
	});
});

test.describe('F07 · Docked Inspector, Helpers & Pure-Eval — Tier 2', () => {
	test('T2-F07-01: editing pure binding expression updates live pure-eval preview dynamically', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F07-01', PURE_EVAL_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			await selectCanvasNode(page, 'doubled');

			const inspector = page.getByTestId('studio-inspector');
			const preview = inspector.getByTestId('inspector-pure-eval-preview');
			await expect(preview).toContainText('20');

			await fillFirstVisibleInput(inspector, /How it is worked out/i, '(+ base 5)');
			const applyBtn = inspector.getByRole('button', { name: /Apply|Save|Update/i }).first();
			if ((await applyBtn.count()) > 0 && (await applyBtn.isVisible())) {
				await applyBtn.click();
			}

			await expect(preview).toContainText('15');
			expect(await getCodeMirrorText(page)).toContain('(+ base 5)');
		});
	});

	test('T2-F07-02: invalid pure expression shows error in preview without crashing Inspector', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F07-02', PURE_EVAL_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			await selectCanvasNode(page, 'doubled');

			const inspector = page.getByTestId('studio-inspector');
			await fillFirstVisibleInput(inspector, /How it is worked out/i, '(unknown-fn 123)');
			const applyBtn = inspector.getByRole('button', { name: /Apply|Save|Update/i }).first();
			if ((await applyBtn.count()) > 0 && (await applyBtn.isVisible())) {
				await applyBtn.click();
			}

			await expect(inspector).toBeVisible();
			const preview = inspector.getByTestId('inspector-pure-eval-preview');
			await expect(preview).toContainText(/error|unknown|invalid|undefined/i);
		});
	});

	test('T2-F07-03: duplicate helper name triggers inline diagnostic without corrupting AST', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F07-03', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const before = await getCodeMirrorText(page);
			await studioMoreAction(page, 'Helpers');

			const drawer = page.getByTestId('studio-helpers-drawer');
			await expect(drawer).toBeVisible();
			const addBtn = drawer.getByRole('button', { name: /Add helper|New helper/i }).first();
			if ((await addBtn.count()) > 0 && (await addBtn.isVisible())) {
				await addBtn.click();
			}

			await fillFirstVisibleInput(drawer, /name/i, 'format-tag');
			await fillFirstVisibleInput(drawer, /params|parameters|args/i, '[x]');
			await fillFirstVisibleInput(drawer, /body|expr/i, 'x');
			await drawer
				.getByRole('button', { name: /Save|Apply|Upsert|Add/i })
				.last()
				.click();

			await expect(
				drawer
					.getByRole('alert')
					.or(drawer.getByText(/duplicate|exists|already/i))
					.first()
			).toBeVisible();
			await expect(page.getByTestId('studio-syntax-paused-banner')).toHaveCount(0);
			expect(await getCodeMirrorText(page)).toBe(before);
		});
	});

	test("T2-F07-04: editing ControlStepForm updates a loop's time limit in the source", async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F07-04', CONTAINERS_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await selectCanvasNode(page, 'poll-loop');

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();
			await inspector.getByTestId('inspector-if-it-fails').getByRole('button').first().click();
			await fillFirstVisibleInput(inspector, /^Time limit$/i, '5');

			const applyBtn = inspector.getByRole('button', { name: /Apply|Save|Update/i }).first();
			if ((await applyBtn.count()) > 0 && (await applyBtn.isVisible())) {
				await applyBtn.click();
			}

			const source = await getCodeMirrorText(page);
			expect(source).toMatch(/:timeout-ms\s+5000/);
		});
	});

	test('T2-F07-05: Inspector updates cleanly when switching selected node across kinds', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F07-05', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			const canvas = page.getByTestId('studio-canvas');
			const inspector = page.getByTestId('studio-inspector');

			await canvas.getByTestId('studio-node-start').click();
			await expect(inspector).toContainText('orderId');

			await selectCanvasNode(page, 'tax');
			await expect(inspector.getByTestId('inspector-pure-eval-preview')).toBeVisible();

			await selectCanvasNode(page, 'log-total');
			await expect(inspector.getByTestId('inspector-heading')).toContainText('Log total');

			await canvas.getByTestId('studio-node-branch-header').first().click();
			await expect(inspector.getByTestId('inspector-heading')).toContainText('Yes / no');
			await expect(inspector.getByTestId('if-condition-builder')).toBeVisible();
			await expect(inspector.getByTestId('if-rule-field').first()).toHaveValue('total');
			await expect(inspector.getByTestId('if-rule-value').first()).toHaveValue('100');
		});
	});
});

// ===========================================================================
// F08 — Context-Menu Refactors, Reorder & Downstream Consumer Warning
// ===========================================================================

test.describe('F08 · Context-Menu Refactors & Reorder — Tier 1', () => {
	test('T1-F08-01: context menu Wrap in if wraps step and renders branch header + merge', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F08-01', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await openNodeContextMenu(page, 'log-total');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Put inside Yes / no' })
				.click();

			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-branch-header')
			).toHaveCount(2);
			const source = await getCodeMirrorText(page);
			expect(source).toMatch(/\(if\s+[\s\S]*log-total/);
		});
	});

	test('T1-F08-02: context menu Wrap in try wraps step in a try container', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F08-02', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await openNodeContextMenu(page, 'mark-processed');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Put inside If it fails' })
				.click();

			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-container')
			).toHaveCount(1);
			const source = await getCodeMirrorText(page);
			expect(source).toMatch(/\(try[\s\S]*mark-processed/);
		});
	});

	test('T1-F08-03: context menu Wrap in parallel and Add branch creates multi-branch container', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F08-03', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await openNodeContextMenu(page, 'log-total');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Run at the same time' })
				.click();

			const container = page
				.getByTestId('studio-canvas')
				.getByTestId('studio-node-container')
				.first();
			await expect(container).toBeVisible();
			const parallelId = await container.getAttribute('data-node-id');
			expect(parallelId).toBeTruthy();

			await openNodeContextMenu(page, parallelId ?? '');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Add another branch' })
				.click();

			await assertNoNodeOverlap(page.getByTestId('studio-canvas').locator('[data-node-id]'));
			const source = await getCodeMirrorText(page);
			expect(source).toContain('(future');
		});
	});

	test('T1-F08-04: Move up and Move down reorders independent steps within let', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F08-04', INDEPENDENT_STEPS_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const canvas = page.getByTestId('studio-canvas');

			await openNodeContextMenu(page, 'step-b');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: /Move up/i })
				.click();

			const boxBUp = await boxOf(canvas.locator('[data-node-id="step-b"]').first());
			const boxAUp = await boxOf(canvas.locator('[data-node-id="step-a"]').first());
			expect(boxBUp.y).toBeLessThan(boxAUp.y);
			const afterUp = await getCodeMirrorText(page);
			expect(afterUp.indexOf('step-b')).toBeLessThan(afterUp.indexOf('step-a'));

			await openNodeContextMenu(page, 'step-b');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: /Move down/i })
				.click();

			const boxBDown = await boxOf(canvas.locator('[data-node-id="step-b"]').first());
			const boxADown = await boxOf(canvas.locator('[data-node-id="step-a"]').first());
			expect(boxADown.y).toBeLessThan(boxBDown.y);
		});
	});

	test('T1-F08-05: Delete unused step removes node cleanly without warning', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F08-05', UNUSED_STEP_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await openNodeContextMenu(page, 'unused-log');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Remove', exact: true })
				.click();

			await expect(
				page.getByRole('alertdialog').or(page.getByRole('dialog', { name: /Downstream|Confirm/i }))
			).toHaveCount(0);
			await expect(
				page.getByTestId('studio-canvas').locator('[data-node-id="unused-log"]')
			).toHaveCount(0);
			await expect(
				page.getByTestId('studio-canvas').locator('[data-node-id="keep-log"]')
			).toHaveCount(1);
			const source = await getCodeMirrorText(page);
			expect(source).not.toContain('unused-log');
			expect(source).toContain('keep-log');
		});
	});
});

test.describe('F08 · Context-Menu Refactors & Reorder — Tier 2', () => {
	test('T2-F08-01: Delete producer binding opens downstream consumer warning listing affected consumers', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F08-01', DATAFLOW_SHADOWING_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			const producerX = page
				.getByTestId('studio-canvas')
				.locator('[data-testid="studio-node-binding"][data-node-id="x"]')
				.first();
			const xNodeId = await producerX.getAttribute('data-node-id');
			expect(xNodeId).toBeTruthy();

			await openNodeContextMenu(page, xNodeId ?? '');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Remove', exact: true })
				.click();

			const dialog = page
				.getByRole('alertdialog')
				.or(page.getByRole('dialog', { name: /Downstream|Confirm/i }))
				.first();
			await expect(dialog).toBeVisible();
			await expect(dialog).toContainText(/\by\b/);
		});
	});

	test('T2-F08-02: clicking Cancel on downstream consumer warning leaves lispSource unchanged', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F08-02', DATAFLOW_SHADOWING_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			const before = await getCodeMirrorText(page);

			const producerX = page
				.getByTestId('studio-canvas')
				.locator('[data-testid="studio-node-binding"][data-node-id="x"]')
				.first();
			const xNodeId = await producerX.getAttribute('data-node-id');

			await openNodeContextMenu(page, xNodeId ?? '');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Remove', exact: true })
				.click();

			const dialog = page
				.getByRole('alertdialog')
				.or(page.getByRole('dialog', { name: /Downstream|Confirm/i }))
				.first();
			await expect(dialog).toBeVisible();
			await dialog.getByRole('button', { name: /Cancel/i }).click();
			await expect(dialog).toBeHidden();

			expect(await getCodeMirrorText(page)).toBe(before);
		});
	});

	test('T2-F08-03: clicking Confirm on downstream consumer warning deletes binding and updates .clj', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F08-03', DATAFLOW_SHADOWING_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);

			const producerX = page
				.getByTestId('studio-canvas')
				.locator('[data-testid="studio-node-binding"][data-node-id="x"]')
				.first();
			const xNodeId = await producerX.getAttribute('data-node-id');

			await openNodeContextMenu(page, xNodeId ?? '');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Remove', exact: true })
				.click();

			const dialog = page
				.getByRole('alertdialog')
				.or(page.getByRole('dialog', { name: /Downstream|Confirm/i }))
				.first();
			await expect(dialog).toBeVisible();
			await dialog.getByRole('button', { name: /Confirm/i }).click();
			await expect(dialog).toBeHidden();

			const after = await getCodeMirrorText(page);
			expect(after).not.toContain('x (+ a b)');
		});
	});

	test('T2-F08-04: Move up inverting a DataFlowEdge dependency warns or blocks inversion', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F08-04', DATAFLOW_SHADOWING_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			const before = await getCodeMirrorText(page);

			const consumerY = page
				.getByTestId('studio-canvas')
				.locator('[data-testid="studio-node-binding"][data-node-id="y"]')
				.first();
			const yNodeId = await consumerY.getAttribute('data-node-id');

			await openNodeContextMenu(page, yNodeId ?? '');
			const moveUpItem = page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: /Move up/i });

			if (await moveUpItem.isEnabled()) {
				await moveUpItem.click();
				const warning = page
					.getByRole('alertdialog')
					.or(page.getByRole('dialog', { name: /Downstream|Warning|Dependency/i }))
					.or(page.getByRole('alert'))
					.first();
				await expect(warning).toBeVisible();
			} else {
				await expect(moveUpItem).toBeDisabled();
			}

			const after = await getCodeMirrorText(page);
			expect(after.indexOf('x (+ a b)')).toBeLessThan(after.indexOf('y (* x 2)'));
			expect(after).toBe(before);
		});
	});

	test('T2-F08-05: deleting sole binding in (let [...]) unwraps empty let cleanly', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F08-05', SOLE_BINDING_LET_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, true);
			await openNodeContextMenu(page, 'temp');
			await page
				.getByTestId('studio-node-context-menu')
				.getByRole('menuitem', { name: 'Remove', exact: true })
				.click();

			const after = await getCodeMirrorText(page);
			expect(after).not.toContain('(let');
			expect(after).toContain('wf/log');
			expect(after).toContain('log-final');
		});
	});
});

// ===========================================================================
// F09 — CodeMirror 6 Pane, Bidirectional Sync, Format & Syntax Paused
// ===========================================================================

test.describe('F09 · CodeMirror 6 Pane & Bidirectional Sync — Tier 1', () => {
	test('T1-F09-01: Flow | Split | Code radio switch shows and hides canvas and code pane', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F09-01', SMOKE_LISP_SOURCE, async () => {
			const canvas = page.getByTestId('studio-canvas');
			const codePane = page.getByTestId('studio-code-pane');

			await setViewMode(page, 'Flow');
			await expect(canvas).toBeVisible();
			await expect(codePane).toBeHidden();

			await setViewMode(page, 'Split');
			await expect(canvas).toBeVisible();
			await expect(codePane).toBeVisible();

			await setViewMode(page, 'Code');
			await expect(codePane).toBeVisible();
			await expect(canvas).toBeHidden();
		});
	});

	test('T1-F09-02: selecting canvas node highlights corresponding span in CodeMirror', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F09-02', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await selectCanvasNode(page, 'mark-processed');

			const codePane = page.getByTestId('studio-code-pane');
			const highlight = codePane
				.locator(
					'[class*="active-node"], [class*="highlight"], [data-active-span="true"], .cm-selectionBackground'
				)
				.first();
			await expect(highlight).toBeVisible();
		});
	});

	test('T1-F09-03: moving cursor in CodeMirror syncs canvas selection and Inspector', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F09-03', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const codePane = page.getByTestId('studio-code-pane');
			await codePane.locator('.cm-content').first().waitFor({ state: 'visible' });
			const targetLine = codePane.locator('.cm-line').filter({ hasText: 'mark-processed' }).first();
			const targetToken = targetLine.getByText('mark-processed').first();
			await targetToken.scrollIntoViewIfNeeded();
			await expect(targetToken).toBeVisible();
			await targetToken.click();

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector.getByTestId('inspector-heading')).toContainText('Mark processed');
		});
	});

	test('T1-F09-04: Format button and Cmd+Shift+F canonicalize messy whitespace', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F09-04', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const messy = `(ns   e2e.minimal-single-expr
  (:require   [runtara.core   :as wf]))

(def config   {:name   "E2E Minimal Single Expr"})

(defn run   [data]
      ^{:id   "log-1"} (wf/log    :info    "hello"))`;
			await replaceCodeMirrorText(page, messy);

			await studioMoreAction(page, 'Format');
			const formattedByBtn = await getCodeMirrorText(page);
			expect(formattedByBtn).not.toMatch(/\S {2,}/);
			expect(formattedByBtn).toContain('^{:id "log-1"} (wf/log :info "hello"))');

			await replaceCodeMirrorText(page, messy);
			await page.getByTestId('studio-code-pane').locator('.cm-content').first().click();
			await page.keyboard.press('ControlOrMeta+Shift+f');
			const formattedByKey = await getCodeMirrorText(page);
			expect(formattedByKey).toBe(formattedByBtn);
		});
	});

	test('T1-F09-05: typing valid edit in CodeMirror updates canvas nodes live', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F09-05', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const canvas = page.getByTestId('studio-canvas');
			await expect(canvas.getByTestId('studio-node-step')).toHaveCount(1);

			const twoSteps = `(ns e2e.minimal-single-expr
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Minimal Single Expr"})

(defn run [data]
  (let [_ ^{:id "log-1"} (wf/log :info "hello")]
    ^{:id "delay-2"} (wf/delay 500)))
`;
			await replaceCodeMirrorText(page, twoSteps);

			await expect(canvas.getByTestId('studio-node-step')).toHaveCount(2);
			await expect(canvas.locator('[data-node-id="delay-2"]')).toBeVisible();
			await assertNoNodeOverlap(canvas.locator('[data-node-id]'));
		});
	});
});

test.describe('F09 · CodeMirror 6 Pane & Bidirectional Sync — Tier 2', () => {
	test('T2-F09-01: invalid syntax preserves lastValidFlowGraph and renders paused banner', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F09-01', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const canvas = page.getByTestId('studio-canvas');
			await expect(canvas.locator('[data-node-id="log-total"]')).toBeVisible();

			await replaceCodeMirrorText(page, INVALID_SYNTAX_LISP_SOURCE);

			const banner = page.getByTestId('studio-syntax-paused-banner');
			await expect(banner).toBeVisible();
			await expect(banner).toContainText('Syntax error — canvas paused');
			await expect(canvas.locator('[data-node-id="log-total"]')).toBeVisible();
		});
	});

	test('T2-F09-02: fixing closing parenthesis resumes live canvas projection and dismisses banner', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F09-02', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await replaceCodeMirrorText(page, INVALID_SYNTAX_LISP_SOURCE);
			await expect(page.getByTestId('studio-syntax-paused-banner')).toBeVisible();

			await replaceCodeMirrorText(page, MINIMAL_SINGLE_EXPR_LISP_SOURCE);
			await expect(page.getByTestId('studio-syntax-paused-banner')).toBeHidden();
			await expect(
				page.getByTestId('studio-canvas').locator('[data-node-id="log-1"]')
			).toBeVisible();
		});
	});

	test('T2-F09-03: SEMANTIC_DIAGNOSTIC_LISP_SOURCE renders inline Rust diagnostic without blanking code pane', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F09-03', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await replaceCodeMirrorText(page, SEMANTIC_DIAGNOSTIC_LISP_SOURCE);
			const codePane = page.getByTestId('studio-code-pane');
			await expect(codePane).toBeVisible();
			expect(await getCodeMirrorText(page)).toContain('(atom 0)');

			const diag = codePane
				.locator('.cm-diagnostic, .cm-lint-marker, .cm-lint-marker-error, [data-diagnostic-code]')
				.or(page.getByTestId('studio-validation-errors').locator('[data-diagnostic-code], li, div'))
				.first();
			await expect(diag).toBeVisible();
		});
	});

	test('T2-F09-04: switching Flow | Split | Code preserves unsaved lispSource edits', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F09-04', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const edited = MINIMAL_SINGLE_EXPR_LISP_SOURCE.replace('"hello"', '"unsaved-edit"');
			await replaceCodeMirrorText(page, edited);

			await setViewMode(page, 'Flow');
			await setViewMode(page, 'Code');
			expect(await getCodeMirrorText(page)).toContain('unsaved-edit');
		});
	});

	test('T2-F09-05: formatting is idempotent on second Format invocation', async ({ page }) => {
		await withLispWorkflow(page, 'T2-F09-05', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await studioMoreAction(page, 'Format');
			const once = await getCodeMirrorText(page);
			await studioMoreAction(page, 'Format');
			const twice = await getCodeMirrorText(page);
			expect(twice).toBe(once);
		});
	});
});

// ===========================================================================
// F10 — Undo / Redo Stack
// ===========================================================================

test.describe('F10 · Undo / Redo Stack — Tier 1', () => {
	test('T1-F10-01: Undo visual InsertAt edit reverts canvas and .clj', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F10-01', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const initial = await getCodeMirrorText(page);
			const steps = page.getByTestId('studio-canvas').getByTestId('studio-node-step');

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Wait for a while', { 'How long': '150' });
			await expect(dialog).toBeHidden();
			await expect(steps).toHaveCount(2);

			await page.getByRole('button', { name: /Undo/i }).click();
			await expect(steps).toHaveCount(1);
			expect(await getCodeMirrorText(page)).toBe(initial);
		});
	});

	test('T1-F10-02: Redo restores visual InsertAt edit', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F10-02', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const steps = page.getByTestId('studio-canvas').getByTestId('studio-node-step');

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Wait for a while', { 'How long': '150' });
			await expect(dialog).toBeHidden();
			await expect(steps).toHaveCount(2);

			await page.getByRole('button', { name: /Undo/i }).click();
			await expect(steps).toHaveCount(1);

			await page.getByRole('button', { name: /Redo/i }).click();
			await expect(steps).toHaveCount(2);
			expect(await getCodeMirrorText(page)).toContain('wf/delay');
		});
	});

	test('T1-F10-03: Undo CodeMirror edit via Undo button reverts .clj', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F10-03', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const modified = MINIMAL_SINGLE_EXPR_LISP_SOURCE.replace('"hello"', '"cm-updated"');
			await replaceCodeMirrorText(page, modified);
			expect(await getCodeMirrorText(page)).toContain('cm-updated');

			await page.getByRole('button', { name: /Undo/i }).click();
			expect(await getCodeMirrorText(page)).toContain('"hello"');
		});
	});

	test('T1-F10-04: Redo CodeMirror edit via Redo button restores .clj', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F10-04', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const modified = MINIMAL_SINGLE_EXPR_LISP_SOURCE.replace('"hello"', '"cm-redo"');
			await replaceCodeMirrorText(page, modified);

			await page.getByRole('button', { name: /Undo/i }).click();
			expect(await getCodeMirrorText(page)).toContain('"hello"');

			await page.getByRole('button', { name: /Redo/i }).click();
			expect(await getCodeMirrorText(page)).toContain('cm-redo');
		});
	});

	test('T1-F10-05: multi-step Undo chain across mixed visual and code edits', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F10-05', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const s0 = await getCodeMirrorText(page);

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Wait for a while', { 'How long': '200' });
			await expect(dialog).toBeHidden();
			const s1 = await getCodeMirrorText(page);
			expect(s1).toContain('wf/delay');

			const s2 = s1.replace('"hello"', '"step-two"');
			await replaceCodeMirrorText(page, s2);
			expect(await getCodeMirrorText(page)).toContain('step-two');

			const undoBtn = page.getByRole('button', { name: /Undo/i });
			await undoBtn.click();
			expect(await getCodeMirrorText(page)).toBe(s1);

			await undoBtn.click();
			expect(await getCodeMirrorText(page)).toBe(s0);
		});
	});
});

test.describe('F10 · Undo / Redo Stack — Tier 2', () => {
	test('T2-F10-01: Undo button is disabled when stack is empty', async ({ page }) => {
		await withLispWorkflow(page, 'T2-F10-01', SMOKE_LISP_SOURCE, async () => {
			await expect(page.getByRole('button', { name: /Undo/i })).toBeDisabled();
		});
	});

	test('T2-F10-02: Redo is disabled when empty and cleared after new post-undo edit', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F10-02', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			const redoBtn = page.getByRole('button', { name: /Redo/i });
			await expect(redoBtn).toBeDisabled();

			const dialog = await openStepPickerFromEdge(page, 0);
			await pickStep(page, 'Wait for a while', { 'How long': '100' });
			await expect(dialog).toBeHidden();

			await page.getByRole('button', { name: /Undo/i }).click();
			await expect(redoBtn).toBeEnabled();

			await replaceCodeMirrorText(
				page,
				MINIMAL_SINGLE_EXPR_LISP_SOURCE.replace('"hello"', '"branch-edit"')
			);
			await expect(redoBtn).toBeDisabled();
		});
	});

	test('T2-F10-03: Undo after Syntax error — canvas paused recovers last valid source', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F10-03', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await replaceCodeMirrorText(page, INVALID_SYNTAX_LISP_SOURCE);
			await expect(page.getByTestId('studio-syntax-paused-banner')).toBeVisible();

			await page.getByRole('button', { name: /Undo/i }).click();
			await expect(page.getByTestId('studio-syntax-paused-banner')).toBeHidden();
			expect(await getCodeMirrorText(page)).toContain('log-total');
		});
	});

	test('T2-F10-04: viewer mode disallows undo/redo mutations', async ({ page }) => {
		const listener = attachErrorListeners(page);
		await bootstrapAppOrigin(page);
		const { id } = await createLispWorkflowViaApi(page, {
			name: 'T2-F10-04',
			lispSource: SMOKE_LISP_SOURCE
		});
		try {
			await routePermissions(page, 'viewer');
			await openStudio(page, `/workflows/${encodeURIComponent(id)}/edit`);
			await expect(page.getByTestId('studio-workspace')).toBeVisible();
			await expect(page.getByTestId('studio-canvas')).toBeVisible();
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-start')
			).toBeVisible();

			const undoBtn = page.getByRole('button', { name: /^Undo$/i }).first();
			const redoBtn = page.getByRole('button', { name: /^Redo$/i }).first();
			const saveBtn = page.getByRole('button', { name: /^Save$/i }).first();
			let disabledChecked = 0;
			for (const btn of [undoBtn, redoBtn, saveBtn]) {
				if ((await btn.count()) > 0 && (await btn.isVisible())) {
					await expect(btn).toBeDisabled();
					disabledChecked++;
				}
			}
			expect(disabledChecked).toBeGreaterThanOrEqual(2);
			expect(listener.errors).toEqual([]);
		} finally {
			listener.dispose();
			await clearApiIntercepts(page).catch(() => undefined);
			await deleteWorkflowViaApi(page, id);
		}
	});

	test('T2-F10-05: Undo and Redo preserve Show bindings UI toggle state', async ({ page }) => {
		await withLispWorkflow(page, 'T2-F10-05', SMOKE_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await toggleShowBindings(page, false);
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-binding')
			).toHaveCount(0);

			await replaceCodeMirrorText(page, SMOKE_LISP_SOURCE.replace('"Order "', '"Order #"'));
			await page.getByRole('button', { name: /Undo/i }).click();
			await expectShowBindings(page, false);
			await expect(
				page.getByTestId('studio-canvas').getByTestId('studio-node-binding')
			).toHaveCount(0);

			await page.getByRole('button', { name: /Redo/i }).click();
			await expectShowBindings(page, false);
		});
	});
});

// ===========================================================================
// F11 — Validation, Save, Compile & Execute Lifecycle
// ===========================================================================

test.describe('F11 · Validation, Save, Compile & Execute — Tier 1', () => {
	test('T1-F11-01: Validate on valid workflow shows clean status', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F11-01', SMOKE_LISP_SOURCE, async () => {
			await studioMoreAction(page, 'Validate');
			await expect(page.getByTestId('studio-status-banner')).toContainText('Valid');
		});
	});

	test('T1-F11-02: autosave sends PUT /source with source, base and layoutSidecar and persists across reload', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F11-02', CONTAINERS_LISP_SOURCE, async (workflowId) => {
			await setViewMode(page, 'Split');
			const edited = CONTAINERS_LISP_SOURCE.replace(
				'Structured layout containers and branching showcase',
				'Persisted via Studio Save'
			);
			const saveReqPromise = page.waitForRequest(
				(req) => req.method() === 'PUT' && req.url().includes(`/workflows/${workflowId}/source`)
			);
			const saveResPromise = waitForSourceSave(page, workflowId);
			// No Save button: the draft saves itself a moment after the edit.
			await replaceCodeMirrorText(page, edited);

			const req = await saveReqPromise;
			const res = await saveResPromise;
			expect(res.ok()).toBe(true);

			const payload = req.postDataJSON() as Record<string, unknown>;
			expect(typeof payload.source).toBe('string');
			expect(String(payload.source)).toContain('Persisted via Studio Save');
			expect(payload).toHaveProperty('base');
			expect(payload).toHaveProperty('layoutSidecar');
			await expectDraftSaved(page);

			await reloadStudio(page);
			await setViewMode(page, 'Code');
			expect(await getCodeMirrorText(page)).toContain('Persisted via Studio Save');
		});
	});

	test('T1-F11-03: Publish compiles the draft and makes it live', async ({ page }) => {
		await withLispWorkflow(page, 'T1-F11-03', SMOKE_LISP_SOURCE, async (workflowId) => {
			await setViewMode(page, 'Split');
			await replaceCodeMirrorText(
				page,
				SMOKE_LISP_SOURCE.replace('Canonical DSL 4.0 smoke workflow', 'Publish me')
			);
			await expectDraftSaved(page);

			const compileResPromise = page.waitForResponse(
				(res) =>
					res.request().method() === 'POST' &&
					res.url().includes(`/workflows/${workflowId}/`) &&
					res.url().includes('/compile')
			);
			await page.getByRole('button', { name: /^Publish$/ }).click();
			const dialog = page.getByRole('dialog', { name: /Publish version \d+\?/ });
			await expect(dialog).toBeVisible();
			await dialog.getByRole('button', { name: /^Publish v\d+$/ }).click();
			const compileRes = await compileResPromise;
			expect(compileRes.ok()).toBe(true);
			await expect(dialog).toBeHidden();
			await expect(page.getByTestId('studio-status-banner')).toContainText(/Published v\d+/);
			await expect(studioStateText(page)).toContainText(/Live/);
		});
	});

	test('T1-F11-04: Test run triggers POST execute and returns instance status', async ({
		page
	}) => {
		await withLispWorkflow(
			page,
			'T1-F11-04',
			MINIMAL_SINGLE_EXPR_LISP_SOURCE,
			async (workflowId) => {
				const executeResPromise = page.waitForResponse(
					(res) =>
						res.request().method() === 'POST' &&
						res.url().includes(`/workflows/${workflowId}/execute`)
				);
				await page.getByRole('button', { name: /^Test run$/i }).click();

				const runDialog = page.getByRole('dialog', { name: /Test run/i }).first();
				if ((await runDialog.count()) > 0 && (await runDialog.isVisible())) {
					await runDialog.getByRole('button', { name: /^Run$/i }).click();
				}

				const execRes = await executeResPromise;
				expect(execRes.ok()).toBe(true);
				const body = (await execRes.json()) as Record<string, unknown>;
				expect(JSON.stringify(body)).toMatch(/id|instanceId|status|running|completed/i);
			}
		);
	});

	test('T1-F11-05: GET source reflects the saved draft version after autosave', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T1-F11-05', SMOKE_LISP_SOURCE, async (workflowId) => {
			const before = await getWorkflowViaApi(page, workflowId);
			await setViewMode(page, 'Split');
			const saveResPromise = waitForSourceSave(page, workflowId);
			await replaceCodeMirrorText(
				page,
				SMOKE_LISP_SOURCE.replace('Canonical DSL 4.0 smoke workflow', 'Updated API check')
			);
			const saveRes = await saveResPromise;
			expect(saveRes.ok()).toBe(true);
			const saved = (await saveRes.json()) as Record<string, unknown>;
			const savedData = (saved.data ?? saved) as Record<string, unknown>;

			const res = await apiFetchInPage(
				page,
				'GET',
				`/api/runtime/workflows/${encodeURIComponent(workflowId)}/source`
			);
			expect(res.ok).toBe(true);
			const stored = unwrapEnvelope(res.json);
			expect(String(stored.source)).toContain('Updated API check');
			expect(Number(stored.version ?? savedData.version ?? 0)).toBeGreaterThanOrEqual(
				Number(before.currentVersionNumber ?? 0)
			);
		});
	});
});

test.describe('F11 · Validation, Save, Compile & Execute — Tier 2', () => {
	test('T2-F11-01: Validate on VALIDATION_DIAGNOSTIC_LISP_SOURCE displays diagnostic linked to nodeId', async ({
		page
	}) => {
		await withLispWorkflow(page, 'T2-F11-01', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await replaceCodeMirrorText(page, VALIDATION_DIAGNOSTIC_LISP_SOURCE);
			await studioMoreAction(page, 'Validate');

			// The header's problem count opens the list of problems.
			await page.getByTestId('studio-problems').click();
			const diagPanel = page.getByTestId('studio-validation-errors');
			const diagItem = diagPanel
				.locator('[data-diagnostic-code="E135"]')
				.or(diagPanel.getByText(/E135|undeclared/i))
				.first();
			await expect(diagItem).toBeVisible();
			await diagItem.click();

			const inspector = page.getByTestId('studio-inspector');
			await expect(inspector).toBeVisible();
			await expect(inspector.getByTestId('inspector-heading')).toContainText('Bad state');
		});
	});

	test('T2-F11-02: Publish is blocked when workflow has validation errors', async ({ page }) => {
		await withLispWorkflow(page, 'T2-F11-02', MINIMAL_SINGLE_EXPR_LISP_SOURCE, async () => {
			await setViewMode(page, 'Split');
			await replaceCodeMirrorText(page, VALIDATION_DIAGNOSTIC_LISP_SOURCE);

			await expect(page.getByTestId('studio-problems')).toBeVisible();
			const publishBtn = page.getByRole('button', { name: /^Publish$/ });
			await expect(publishBtn).toBeDisabled();
			await expect(publishBtn).toHaveAttribute('title', 'Fix the problems before publishing');
			// A draft with errors is not saved either.
			await expect(studioStateText(page)).toContainText('Not saved');
		});
	});

	test('T2-F11-03: save HTTP 500 shows error banner without losing unsaved edits', async ({
		page
	}) => {
		await withLispWorkflow(
			page,
			'T2-F11-03',
			MINIMAL_SINGLE_EXPR_LISP_SOURCE,
			async () => {
				await setViewMode(page, 'Split');
				await interceptApiStatus(
					page,
					'/source',
					500,
					{ success: false, error: 'INTERNAL', message: 'Save failed on server' },
					'PUT'
				);

				const edited = MINIMAL_SINGLE_EXPR_LISP_SOURCE.replace('"hello"', '"Unsaved Keep Me"');
				await replaceCodeMirrorText(page, edited);

				await expect(page.getByRole('alert').filter({ hasText: /Save failed/i })).toBeVisible({
					timeout: 10_000
				});
				await expect(studioStateText(page)).not.toContainText('Saved');
				expect(await getCodeMirrorText(page)).toContain('Unsaved Keep Me');

				await clearApiIntercepts(page);
			},
			{ allowConsolePatterns: [/status of 500\b|500 \(Internal Server Error\)/i] }
		);
	});

	test('T2-F11-04: Publish with compile HTTP 422 displays the error cleanly', async ({ page }) => {
		await withLispWorkflow(
			page,
			'T2-F11-04',
			SMOKE_LISP_SOURCE,
			async () => {
				await setViewMode(page, 'Split');
				await replaceCodeMirrorText(
					page,
					SMOKE_LISP_SOURCE.replace('Canonical DSL 4.0 smoke workflow', 'Will not compile')
				);
				await expectDraftSaved(page);
				await interceptApiStatus(
					page,
					'/compile',
					422,
					{
						success: false,
						error: 'COMPILE_ERROR',
						message: 'Compilation failed at step log-total',
						diagnostics: [{ code: 'E135', message: 'Compile error in log-total' }]
					},
					'POST'
				);

				await page.getByRole('button', { name: /^Publish$/ }).click();
				const dialog = page.getByRole('dialog', { name: /Publish version \d+\?/ });
				await dialog.getByRole('button', { name: /^Publish v\d+$/ }).click();
				await expect(
					dialog
						.getByTestId('studio-publish-error')
						.or(page.getByRole('alert').filter({ hasText: /Compilation failed|E135|error/i }))
						.first()
				).toBeVisible();
				// Still a draft: nothing went live.
				await expect(studioStateText(page)).toContainText('Editing');

				await clearApiIntercepts(page);
			},
			{ allowConsolePatterns: [/status of 422\b|422 \(Unprocessable/i] }
		);
	});

	test('T2-F11-05: the header goes from Editing to Saved after the autosave', async ({ page }) => {
		await withLispWorkflow(
			page,
			'T2-F11-05',
			MINIMAL_SINGLE_EXPR_LISP_SOURCE,
			async (workflowId) => {
				await setViewMode(page, 'Split');
				await expect(studioStateText(page)).toContainText(/^Live/);

				const saveDone = waitForSourceSave(page, workflowId);
				await replaceCodeMirrorText(
					page,
					MINIMAL_SINGLE_EXPR_LISP_SOURCE.replace('"hello"', '"dirty-check"')
				);
				await expect(studioStateText(page)).toContainText(/^Editing draft of v\d+/);
				const res = await saveDone;
				expect(res.ok()).toBe(true);

				await expectDraftSaved(page);
				const menu = await openStudioMoreMenu(page);
				await expect(menu.getByTestId('studio-discard-draft')).toBeVisible();
			}
		);
	});
});
