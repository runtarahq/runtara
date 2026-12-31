import { expect, test, type Page } from '@playwright/test';
import {
	attachErrorListeners,
	bootstrapAppOrigin,
	createLispWorkflowViaApi,
	deleteWorkflowViaApi,
	getCodeMirrorText,
	openStudio,
	openStudioMoreMenu,
	replaceCodeMirrorText,
	setViewMode
} from './studio-helpers';

const HORIZON_AND_UPGRADE_SOURCE = `(ns e2e.horizon-features
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Horizon Features"
   :inputs {:status {:type :string :required true :enum ["paid" "pending"]}
            :xs {:type :array :required true}
            :ys {:type :array :required true}}})

(defn run [data]
  (let [meta (assoc data :tag "v1")
        _ ^{:id "discard-list"} (mapv (fn [x] ^{:id "discard-log"} (wf/log :info "skip")) (:xs data))
        nested ^{:id "outer-list"}
               (mapv (fn [x]
                       ^{:id "inner-list"}
                       (mapv (fn [y] ^{:id "inner-log"} (wf/log :info "item")) (:ys data)))
                     (:xs data))
        a (future ^{:id "branch-a"} (wf/delay 50))
        b (future ^{:id "branch-b"} (wf/delay 50))]
    {:tag (:tag meta)
     :status (:status meta)
     :nested nested
     :done [@a @b]}))
`;

const SIMPLE_PUBLISH_SOURCE = `(ns e2e.publish-upgrade
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Publish Upgrade"
   :inputs {:status {:type :string :required true :enum ["paid" "pending"]}}})

(defn run [data]
  (let [_ ^{:id "step-log"} (wf/log :info "hello")
        _ ^{:id "step-wait"} (wf/delay 100)]
    {:ok true :status (:status data)}))
`;

async function withWorkflow(
	page: Page,
	name: string,
	lispSource: string,
	fn: (workflowId: string) => Promise<void>
): Promise<void> {
	const listener = attachErrorListeners(page);
	await bootstrapAppOrigin(page);
	const { id } = await createLispWorkflowViaApi(page, { name, lispSource });
	try {
		await openStudio(page, `/workflows/${encodeURIComponent(id)}/edit`);
		await fn(id);
	} finally {
		listener.dispose();
		await deleteWorkflowViaApi(page, id);
	}
	expect(listener.errors).toEqual([]);
}

test.describe('Studio compiler & Event-Horizon UI features', () => {
	test('surfaces E035/W088 diagnostics and applies one-click rename-reference quick-fix', async ({
		page
	}) => {
		await withWorkflow(
			page,
			`E2E Compiler QuickFix ${Date.now()}`,
			SIMPLE_PUBLISH_SOURCE,
			async () => {
				await setViewMode(page, 'Split');

				const brokenSource = `(ns e2e.publish-upgrade
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Publish Upgrade"
   :inputs {:status {:type :string :required true :enum ["paid" "pending"]}}})

(defn run [data]
  (let [_ ^{:id "step-log"} (wf/log :info "hello")]
    (if (= (:status data) "paidd")
      {:ok true}
      {:ok false})))
`;
				await replaceCodeMirrorText(page, brokenSource);

				// Problems pill appears with error + warning (E035 + W088).
				const problemsBtn = page.getByTestId('studio-problems');
				await expect(problemsBtn).toBeVisible();
				await problemsBtn.click();

				const popover = page.getByTestId('studio-validation-errors');
				await expect(popover).toBeVisible();
				await expect(popover.locator('[data-diagnostic-code="E035"]')).toBeVisible();
				await expect(popover.locator('[data-diagnostic-code="W088"]')).toBeVisible();

				// One-click quick fix replaces `"paidd"` with `"paid"`.
				const fixBtn = popover.getByTestId('diagnostic-quick-fix').first();
				await expect(fixBtn).toContainText('paid');
				await fixBtn.click();

				await expect.poll(async () => getCodeMirrorText(page)).toContain('"paid"');
				await expect(page.getByTestId('studio-problems')).toHaveCount(0);
			}
		);
	});

	test('shows Snapshots & Waves drawer (W108 budget, optimizations, waves) and canvas Snapshot weights overlay', async ({
		page
	}) => {
		await withWorkflow(
			page,
			`E2E Horizon Drawer ${Date.now()}`,
			HORIZON_AND_UPGRADE_SOURCE,
			async () => {
				// Open Snapshots drawer from the bottom bar.
				const toggle = page.getByTestId('studio-horizon-toggle');
				await expect(toggle).toBeVisible();
				await toggle.click();

				const drawer = page.getByTestId('horizon-drawer');
				await expect(drawer).toBeVisible();

				// Budget strip shows peak buffers = 2, auto-narrowed >= 1, elided lists >= 1.
				const strip = drawer.getByTestId('horizon-budget-strip');
				await expect(strip).toBeVisible();
				await expect(strip).toContainText('Max buffers: 2');
				await expect(strip).toContainText('Auto-narrowed: 1');
				await expect(strip).toContainText('Elided lists: 1');

				// Advisories tab shows W108 nested list buffer warning.
				await expect(drawer.getByTestId('horizon-advisories-list')).toContainText('W108');

				// Waves tab lists the parallel future group.
				await drawer.getByRole('tab', { name: /Waves/ }).click();
				await expect(drawer.getByTestId('horizon-waves-list')).toBeVisible();

				// Snapshots & optimizations tab lists auto-narrowed `meta` and elided list.
				await drawer.getByRole('tab', { name: /Snapshots & optimizations/ }).click();
				const optList = drawer.getByTestId('horizon-optimizations-list');
				await expect(optList).toContainText('meta');
				await expect(optList).toContainText('Result buffer elided (O(1))');

				// Toggle Snapshot weights in the ⋯ menu and verify canvas pills render.
				const menu = await openStudioMoreMenu(page);
				await menu.getByTestId('studio-toggle-snapshot-weights').click();
				await expect(
					page.getByTestId('studio-canvas').getByTestId('studio-node-snapshot-weight').first()
				).toBeVisible();
			}
		);
	});

	test('previews parked-run upgrade compatibility in PublishDialog for safe-replay vs incompatible edits', async ({
		page
	}) => {
		await withWorkflow(
			page,
			`E2E Publish Compat ${Date.now()}`,
			SIMPLE_PUBLISH_SOURCE,
			async () => {
				await setViewMode(page, 'Split');

				// 1. Pure return-value change -> safe-replay (or fast-restore).
				const safeEdit = SIMPLE_PUBLISH_SOURCE.replace(
					'{:ok true :status (:status data)}',
					'{:ok true :status (:status data) :v 2}'
				);
				await replaceCodeMirrorText(page, safeEdit);

				const publishBtn = page.getByRole('button', { name: 'Publish' });
				await expect(publishBtn).toBeEnabled();
				await publishBtn.click();

				const dialog = page.getByTestId('studio-publish-dialog');
				await expect(dialog).toBeVisible();
				const compat = dialog.getByTestId('publish-upgrade-compatibility');
				await expect(compat).toBeVisible();
				await expect(compat).toHaveAttribute('data-compatibility', /^(safe-replay|fast-restore)$/);
				await expect(compat).toContainText(/Safe replay|Fast restore/);

				await dialog.getByRole('button', { name: 'Cancel' }).click();
				await expect(dialog).toHaveCount(0);

				// 2. Breaking durability change: swap effect type on existing step ID `step-log`.
				const breakingEdit = SIMPLE_PUBLISH_SOURCE.replace(
					'^{:id "step-log"} (wf/log :info "hello")',
					'^{:id "step-log"} (wf/delay 250)'
				);
				await replaceCodeMirrorText(page, breakingEdit);

				await expect(publishBtn).toBeEnabled();
				await publishBtn.click();

				await expect(dialog).toBeVisible();
				await expect(compat).toHaveAttribute('data-compatibility', 'incompatible');
				await expect(compat).toContainText('Incompatible with parked runs');
				await dialog.getByTestId('publish-upgrade-details-toggle').click();
				await expect(dialog.getByTestId('publish-upgrade-findings')).toBeVisible();

				await dialog.getByRole('button', { name: 'Cancel' }).click();
			}
		);
	});
});
