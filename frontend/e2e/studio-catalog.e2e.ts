import { expect, test, type Page, type Request } from '@playwright/test';
import { loadManifest } from './helpers';
import {
	bootstrapAppOrigin,
	createLispWorkflowViaApi,
	deleteWorkflowViaApi,
	openStepPicker,
	openStudio
} from './studio-helpers';

// The Studio loads the agent catalog as it needs it (runtara-cloud docs/agent-catalog-api.md,
// F-A2): opening a workflow asks for the schemas of the capabilities it uses, in one request,
// and for nothing else of the catalog; adding a step searches and loads that one schema.

function makeCatalogSource(slackConnectionId: string): string {
	return `(ns e2e.catalog
  (:require [runtara.core :as wf]
            [http :as http]
            [slack :as slack]))

(def config {:name "Catalog"})

(defn run [data]
  (let [resp ^{:id "fetch"} (http/http-request {:url "https://example.com"})
        _ ^{:id "notify" :connection "${slackConnectionId}"} (slack/send-message {:channel "#ops" :text "done"})]
    {:ok true}))
`;
}

interface CatalogRequest {
	method: string;
	/** The path after `/api/runtime[/<tenant>]`, with its query. */
	path: string;
	body: unknown;
}

/** Every request the page makes to the agent catalog (agents and capabilities). */
function recordCatalogRequests(page: Page): CatalogRequest[] {
	const seen: CatalogRequest[] = [];
	page.on('request', (req: Request) => {
		const url = new URL(req.url());
		const m = /\/api\/runtime(?:\/[^/]+)?(\/(?:agents|capabilities)(?:\/.*)?)$/.exec(url.pathname);
		if (!m) return;
		const raw = req.postData();
		seen.push({
			method: req.method(),
			path: m[1] + url.search,
			body: raw ? JSON.parse(raw) : null
		});
	});
	return seen;
}

test.describe('Agent catalog in the Studio', () => {
	test('opening a workflow loads only the schemas of the capabilities it uses, in one request', async ({
		page
	}) => {
		const m = loadManifest();
		await bootstrapAppOrigin(page);
		const created = await createLispWorkflowViaApi(page, {
			name: `catalog-${Date.now()}`,
			lispSource: makeCatalogSource(m.connections.slack)
		});
		try {
			const requests = recordCatalogRequests(page);
			await openStudio(page, `/workflows/${encodeURIComponent(created.id)}/edit`);
			await expect(
				page.getByTestId('studio-canvas').locator('[data-node-kind="Agent"]')
			).toHaveCount(2);

			// One batch of the two capabilities used; no agent list, no agent fetched whole.
			expect(requests.map((r) => `${r.method} ${r.path}`)).toEqual(['POST /capabilities/schemas']);
			expect(requests[0].body).toEqual({
				capabilities: [
					{ agentId: 'http', capabilityId: 'http-request' },
					{ agentId: 'slack', capabilityId: 'send-message' }
				]
			});
			// The loaded schema is checked: nothing is reported for these two steps.
			await expect(page.getByTestId('studio-problems')).toHaveCount(0);

			// Adding a step searches the catalog (summaries) and loads that one schema.
			requests.length = 0;
			const picker = await openStepPicker(page);
			// The search goes out after the picker's debounce; until it answers the
			// options already shown are only narrowed locally.
			const searched = page.waitForRequest(
				(r) => r.url().includes('/capabilities/search') && /q=send(%20|\+)email/.test(r.url())
			);
			await picker.getByRole('combobox', { name: /Search steps/i }).fill('send email');
			await searched;
			await picker.getByRole('option', { name: /^Send Email\s+SendGrid$/i }).click();
			await expect(picker).toBeHidden();
			await expect(
				page.getByTestId('studio-canvas').locator('[data-node-kind="Agent"]')
			).toHaveCount(3);

			const searches = requests.filter((r) => r.path.startsWith('/capabilities/search'));
			expect(searches.length).toBeGreaterThan(0);
			expect(searches.some((r) => r.path.includes('q=send'))).toBe(true);
			const schemas = requests.filter((r) => r.path === '/capabilities/schemas');
			expect(schemas.map((r) => r.body)).toEqual([
				{ capabilities: [{ agentId: 'sendgrid', capabilityId: 'send-email' }] }
			]);
			expect(requests.filter((r) => /^\/agents(\/|$|\?)/.test(r.path))).toEqual([]);
		} finally {
			await deleteWorkflowViaApi(page, created.id).catch(() => undefined);
		}
	});
});
