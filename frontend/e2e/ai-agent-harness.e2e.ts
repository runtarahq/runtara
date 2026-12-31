import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Locator, type Page } from '@playwright/test';
import { mkdirSync } from 'node:fs';
import path from 'node:path';
import { open, waitForRouteReady } from './helpers';
import { waitForStudioReady } from './studio-helpers';

// Live-instance acceptance spec for F1–F14 against `"Runtara Demo"` (`E2E_BASE_URL=http://localhost:5173`).
// Skipped when E2E_BASE_URL is unset so default containerized `npm run test:e2e` is unaffected.
test.skip(!process.env.E2E_BASE_URL, 'Runs against a live instance via E2E_BASE_URL');

const API_BASE = (process.env.RUNTARA_API_BASE_URL ?? 'http://127.0.0.1:7001').replace(/\/$/, '');
const SCREENSHOT_DIR =
	process.env.E2E_SCREENSHOT_DIR ?? path.join(process.cwd(), 'test-results', 'ai-agent-harness');

function screenshotPath(name: string): string {
	mkdirSync(SCREENSHOT_DIR, { recursive: true });
	return path.join(SCREENSHOT_DIR, name);
}

async function liveApi<T = unknown>(method: string, apiPath: string, body?: unknown): Promise<T> {
	const res = await fetch(`${API_BASE}${apiPath}`, {
		method,
		headers: body !== undefined ? { 'Content-Type': 'application/json' } : {},
		body: body !== undefined ? JSON.stringify(body) : undefined
	});
	const text = await res.text();
	if (!res.ok) {
		throw new Error(`${method} ${apiPath} failed (${res.status}): ${text}`);
	}
	if (!text) return undefined as T;
	const json = JSON.parse(text) as { success?: boolean; data?: T } | T;
	if (
		json &&
		typeof json === 'object' &&
		'success' in json &&
		'data' in json &&
		json.data !== undefined
	) {
		return json.data;
	}
	return json as T;
}

async function auditWcag(page: Page, ready: Locator): Promise<void> {
	await waitForRouteReady(page, ready);
	const result = await new AxeBuilder({ page })
		.withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa'])
		.analyze();
	const problems = result.violations.map(
		(v) =>
			`${v.id}: ${v.help} (${v.nodes
				.map((n) => n.target.join(' '))
				.slice(0, 3)
				.join(', ')})`
	);
	expect(problems).toEqual([]);
}

async function expectNoHorizontalOverflow(page: Page): Promise<void> {
	const overflow = await page.evaluate(
		() => document.documentElement.scrollWidth - window.innerWidth
	);
	expect(overflow).toBeLessThanOrEqual(0);
}

interface DiscoveredDemo {
	topSpaceId: string;
	aiAgentWorkflow: { id: string; name: string; slug: string | null };
	aiAgentRunId: string;
	mcpConnectionId: string;
}

async function discoverDemo(): Promise<DiscoveredDemo> {
	const ws = await liveApi<{ topSpaceId: string; name: string }>('GET', '/api/runtime/workspace');
	const wfPage = await liveApi<{
		content: Array<{
			id: string;
			name: string;
			slug?: string | null;
			publishedAgent?: { slug: string; version: number } | null;
		}>;
	}>('GET', '/api/runtime/workflows?size=100');

	const aiAgentWf =
		wfPage.content.find((w) => w.publishedAgent?.slug === 'ai-agent' || w.slug === 'ai-agent') ??
		wfPage.content.find((w) => w.name === 'AI agent');
	if (!aiAgentWf) {
		throw new Error('Could not find AI agent workflow in Runtara Demo');
	}

	const execs = await liveApi<{
		executions?: Array<{ instanceId?: string; id?: string; workflowId?: string; status?: string }>;
		content?: Array<{ instanceId?: string; id?: string; workflowId?: string; status?: string }>;
	}>('GET', `/api/runtime/executions?workflowId=${encodeURIComponent(aiAgentWf.id)}&size=20`);
	const runs = execs.executions ?? execs.content ?? [];
	let chosenRunId = '';
	for (const r of runs) {
		const rid = r.instanceId ?? r.id ?? '';
		if (!rid) continue;
		const stepsRes = await liveApi<{ steps: Array<{ scopeId?: string | null }> }>(
			'GET',
			`/api/runtime/workflows/${encodeURIComponent(aiAgentWf.id)}/instances/${encodeURIComponent(rid)}/steps?expandScopes=true&limit=100`
		);
		const scopedCount = stepsRes.steps.filter((s) => Boolean(s.scopeId)).length;
		if (scopedCount > 1) {
			chosenRunId = rid;
			break;
		}
		if (!chosenRunId) chosenRunId = rid;
	}
	if (!chosenRunId) {
		throw new Error('Could not find an AI agent run in Runtara Demo');
	}

	const connsRes = await liveApi<{
		connections?: Array<{ id: string; title?: string; integrationId?: string; app?: string }>;
	}>('GET', '/api/runtime/connections');
	const conns = connsRes.connections ?? [];
	const mcpConn = conns.find(
		(c) => c.integrationId === 'mcp' || (c.app ?? '').toLowerCase().includes('mcp')
	);
	if (!mcpConn) {
		throw new Error('Could not find an MCP connection in Runtara Demo');
	}

	return {
		topSpaceId: ws.topSpaceId,
		aiAgentWorkflow: {
			id: aiAgentWf.id,
			name: aiAgentWf.name,
			slug: aiAgentWf.slug ?? null
		},
		aiAgentRunId: chosenRunId,
		mcpConnectionId: mcpConn.id
	};
}

/** Uploads a minimal valid single-page PDF via the live BlobRef upload-init/PUT/commit flow. */
async function uploadSamplePdfBlob(): Promise<Record<string, unknown>> {
	const pdfBytes = Buffer.from(
		'%PDF-1.4\n1 0 obj<<>>endobj\n2 0 obj<< /Length 44 >>stream\nBT /F1 12 Tf 72 720 Td (Invoice #402) Tj ET\nendstream\nendobj\n3 0 obj<< /Type /Catalog /Pages 4 0 R >>endobj\n4 0 obj<< /Type /Pages /Kids [5 0 R] /Count 1 >>endobj\n5 0 obj<< /Type /Page /Parent 4 0 R /MediaBox [0 0 612 792] /Contents 2 0 R >>endobj\nxref\n0 6\n0000000000 65535 f \n0000000009 00000 n \n0000000028 00000 n \n0000000121 00000 n \n0000000170 00000 n \n0000000227 00000 n \ntrailer<< /Size 6 /Root 3 0 R >>\nstartxref\n312\n%%EOF\n',
		'utf8'
	);
	const init = await liveApi<{
		blobId: string;
		uploadMode: string;
		uploadUrl: string;
	}>('POST', '/api/runtime/blobs/upload-init', {
		filename: 'invoice-402.pdf',
		contentType: 'application/pdf',
		sizeBytes: pdfBytes.byteLength
	});
	const putUrl = init.uploadUrl.startsWith('http')
		? init.uploadUrl
		: `${API_BASE}${init.uploadUrl}`;
	const putRes = await fetch(putUrl, {
		method: 'PUT',
		headers: { 'Content-Type': 'application/pdf' },
		body: pdfBytes
	});
	if (!putRes.ok) {
		throw new Error(`Blob PUT failed (${putRes.status}): ${await putRes.text()}`);
	}
	return liveApi<Record<string, unknown>>(
		'POST',
		`/api/runtime/blobs/${encodeURIComponent(init.blobId)}/commit`,
		{}
	);
}

test('01 · Run Inspector: AI agent multi-turn trace, summary strip, and borderless sub-blocks', async ({
	page
}) => {
	const demo = await discoverDemo();
	await open(page, `/runs/${encodeURIComponent(demo.aiAgentRunId)}`);
	await waitForRouteReady(page, page.getByTestId('ai-run-summary'));

	await expect(page.getByTestId('ai-run-summary')).toContainText(/turns?/);
	await expect(page.getByTestId('ai-run-summary')).toContainText(/tool calls?/);
	await expect(page.getByTestId('steps')).toBeVisible();

	// Select an AI turn step (either nested inside loop-iterations or direct step row)
	const turnStep = page
		.getByTestId('loop-iterations')
		.getByTestId('step')
		.filter({ hasText: /turn|chat|agent/i })
		.first();
	if ((await turnStep.count()) > 0) {
		await turnStep.click();
	} else {
		await page.getByTestId('step').first().click();
	}
	await expect(page.getByTestId('step-detail')).toBeVisible();
	await expect(page.getByTestId('ai-step-summary')).toBeVisible();

	// Invariant: summary strip & inner bg-tint cards must not create nested double borders
	const summaryClass = await page.getByTestId('ai-step-summary').getAttribute('class');
	expect(summaryClass).toContain('bg-tint');
	expect(summaryClass).not.toContain('border-hairline');

	await auditWcag(page, page.getByTestId('ai-run-summary'));
	await expectNoHorizontalOverflow(page);
	await page.screenshot({ path: screenshotPath('01-run-agent.png') });
});

test('02 · Settings: scoped/expiring API keys, MCP config, and Workflow tags', async ({ page }) => {
	const keyLabel = `E2E Scoped ${Date.now().toString(36)}`;
	let createdKeyId: string | null = null;
	try {
		await open(page, '/settings');
		await waitForRouteReady(page, page.getByTestId('settings-keys'));
		await expect(page.getByTestId('settings-dimensions')).toBeVisible();

		await page.getByTestId('key-name').fill(keyLabel);
		await page.getByTestId('key-scope').selectOption('read_only');
		await page.getByTestId('key-expiry').selectOption('30d');
		await page.getByTestId('make-key').click();

		await expect(page.getByTestId('new-key')).toBeVisible();
		await expect(page.getByTestId('new-key-value')).toHaveText(/^rt_/);

		const createdRow = page.getByTestId('api-key').filter({ hasText: keyLabel });
		await expect(createdRow).toBeVisible();
		await expect(createdRow.getByTestId('api-key-scope')).toContainText(/read/i);

		await page.getByRole('button', { name: 'Done' }).click();
		await expect(page.getByTestId('new-key')).toHaveCount(0);

		const keys = await liveApi<Array<{ id: string; name: string }>>('GET', '/api/runtime/api-keys');
		createdKeyId = keys.find((k) => k.name === keyLabel)?.id ?? null;

		await auditWcag(page, page.getByTestId('settings-keys'));
		await expectNoHorizontalOverflow(page);
		await page.screenshot({ path: screenshotPath('02-settings-keys.png') });
	} finally {
		if (createdKeyId) {
			await liveApi('DELETE', `/api/runtime/api-keys/${encodeURIComponent(createdKeyId)}`).catch(
				() => undefined
			);
		}
	}
});

test('03 · Run Permissions Dialog: Whole workspace | Narrowed + 6 domains', async ({ page }) => {
	const demo = await discoverDemo();
	await open(page, `/workflows/${encodeURIComponent(demo.aiAgentWorkflow.id)}`);
	await waitForRouteReady(page, page.getByTestId('workflow-page'));

	await page.getByTestId('run-now').click();
	const dialog = page.getByTestId('run-now-dialog');
	await expect(dialog).toBeVisible();

	const editor = dialog.getByTestId('run-permissions-editor');
	await expect(editor).toBeVisible();
	await editor.getByRole('radio', { name: 'Narrowed' }).click();
	await expect(editor.getByTestId('permissions-summary')).toBeVisible();

	await editor.getByTestId('permissions-edit-toggle').click();
	await expect(editor.getByTestId('permissions-fields')).toBeVisible();
	await expect(editor.getByTestId('perm-start-select')).toBeVisible();
	await expect(editor.getByTestId('perm-connections-select')).toBeVisible();
	await expect(editor.getByTestId('perm-http-select')).toBeVisible();
	await expect(editor.getByTestId('perm-signal-select')).toBeVisible();
	await expect(editor.getByTestId('perm-control-select')).toBeVisible();
	await expect(editor.getByTestId('perm-reads-select')).toBeVisible();

	await auditWcag(page, dialog);
	await page.screenshot({ path: screenshotPath('03-permissions-dialog.png') });
	await page.keyboard.press('Escape');
});

test('04 · Workflow Agent & Settings: Published as ai-agent strip and slug lock', async ({
	page
}) => {
	const demo = await discoverDemo();
	await open(page, `/workflows/${encodeURIComponent(demo.aiAgentWorkflow.id)}`);
	await waitForRouteReady(page, page.getByTestId('workflow-agent-strip'));

	await expect(page.getByTestId('workflow-page')).toContainText('Published as ai-agent');
	await expect(page.getByTestId('workflow-agent-strip-row')).toContainText('Called as an agent');
	await expect(page.getByTestId('agent-strip-require')).toContainText(
		'(:require [ai-agent :as ai])'
	);

	await auditWcag(page, page.getByTestId('workflow-agent-strip'));
	await expectNoHorizontalOverflow(page);
	await page.screenshot({ path: screenshotPath('04-workflow-agent.png') });

	await expect(page.getByTestId('workflow-agent-card')).toBeVisible();
	await expect(page.getByTestId('workflow-slug-input')).toBeDisabled();
	await expect(page.getByText('Unpublish this agent before changing its slug.')).toBeVisible();
});

test('05 · Starter Patterns (/new): START FROM A PATTERN creates & cleans up workflow', async ({
	page
}) => {
	let createdWorkflowId = '';
	try {
		await open(page, '/new');
		await waitForRouteReady(page, page.getByTestId('starter-patterns'));

		await expect(page.getByTestId('starter-template-ai-agent')).toBeVisible();
		await expect(page.getByTestId('starter-template-document-extraction-eval')).toBeVisible();
		await expect(page.getByTestId('starter-template-approval-tool')).toBeVisible();
		await expect(page.getByTestId('starter-template-blank')).toBeVisible();

		await auditWcag(page, page.getByTestId('starter-patterns'));
		await expectNoHorizontalOverflow(page);
		await page.screenshot({ path: screenshotPath('05-new-templates.png') });

		const uniqueSlug = `e2e-approval-${Date.now().toString(36)}`;
		await page.getByTestId('starter-template-approval-tool').click();
		await page.getByLabel(/Agent slug/i).fill(uniqueSlug);
		await page.getByRole('button', { name: 'Open in the editor' }).click();
		await expect(page).toHaveURL(/\/workflows\/[^/]+\/edit/);
		await waitForStudioReady(page);
		const m = /\/workflows\/([^/]+)\/edit/.exec(page.url());
		createdWorkflowId = m?.[1] ?? '';
		expect(createdWorkflowId).toBeTruthy();
	} finally {
		if (createdWorkflowId) {
			await liveApi(
				'POST',
				`/api/runtime/workflows/${encodeURIComponent(createdWorkflowId)}/delete`,
				{}
			).catch(() => undefined);
		}
	}
});

test('06 · Studio AI Step Inspector: ModelPicker, Reasoning, Switches, Prompt, Test step', async ({
	page
}) => {
	const demo = await discoverDemo();
	await open(page, `/workflows/${encodeURIComponent(demo.aiAgentWorkflow.id)}/edit`);
	await waitForStudioReady(page);

	// Select the `turn` AI Agent Turn node on the canvas
	const aiNode = page.getByTestId('studio-canvas').locator('[data-node-id="turn"]').first();
	await aiNode.waitFor({ state: 'visible' });
	await aiNode.click();

	await expect(page.getByTestId('inspector-agent-form')).toBeVisible();
	await expect(page.getByTestId('model-picker-input')).toBeVisible();
	await expect(page.getByTestId('agent-test-step-btn')).toBeVisible();

	await auditWcag(page, page.getByTestId('inspector-agent-form'));
	await page.screenshot({ path: screenshotPath('06-studio-ai.png') });
});

test('07 · HITL Side-by-Side PDF Preview (/waiting)', async ({ page }) => {
	let tempWorkflowId = '';
	let tempRunId = '';
	let tempDecision: { id: string; workflowId: string; runId: string; requestId: string } | null =
		null;
	try {
		// Check if any open decision already has an inline-previewable fact; otherwise run a minimal approval workflow with a PDF BlobRef
		const openRes = await liveApi<{
			items: Array<{
				id: string;
				workflowId: string;
				runId: string;
				requestId: string;
				facts?: Array<{ value?: unknown }>;
			}>;
		}>('POST', '/api/runtime/operations/requests/query', { for: 'all', status: 'open' });

		let targetDecisionId = '';
		const existingWithPdf = (openRes.items ?? []).find((d) =>
			JSON.stringify(d.facts ?? []).includes('$runtaraBlob')
		);
		if (existingWithPdf) {
			targetDecisionId = existingWithPdf.id;
		} else {
			const demo = await discoverDemo();
			const pdfBlob = await uploadSamplePdfBlob();
			const wfName = `E2E HITL PDF ${Date.now().toString(36)}`;
			const created = await liveApi<{ id: string }>('POST', '/api/runtime/workflows/create', {
				name: wfName,
				description: 'Temporary HITL PDF preview test',
				spaceId: demo.topSpaceId
			});
			tempWorkflowId = created.id;
			const source = `(ns workflow.e2e-hitl-pdf
  (:require [runtara.core :as wf]))

(def config {:name "${wfName}" :durable true})

(defn run [data]
  (let [ans ^{:id "approve" :name "Approve invoice"}
             (wf/wait-for-signal
               {:message "Approve Invoice #402 for payment?"
                :timeout-ms 3600000
                :action {:key "approve_invoice"
                         :context {:vendor "Alpine Lamp Co" :amount "$1,240.00" :invoice (:invoice data)}}
                :response-schema {:decision {:type :string :required true :enum ["approve" "reject"]}}})]
    {:decision ans}))
`;
			const updated = await liveApi<{ version?: number; currentVersionNumber?: number }>(
				'POST',
				`/api/runtime/workflows/${encodeURIComponent(tempWorkflowId)}/update`,
				{ lispSource: source }
			);
			const ver = Number(updated?.version ?? updated?.currentVersionNumber ?? 2) || 2;
			await liveApi(
				'POST',
				`/api/runtime/workflows/${encodeURIComponent(tempWorkflowId)}/versions/${ver}/compile`,
				{}
			);
			await liveApi(
				'POST',
				`/api/runtime/workflows/${encodeURIComponent(tempWorkflowId)}/versions/${ver}/set-current`,
				{}
			);
			const exec = await liveApi<{ instanceId: string }>(
				'POST',
				`/api/runtime/workflows/${encodeURIComponent(tempWorkflowId)}/execute`,
				{ inputs: { data: { invoice: pdfBlob }, variables: {} } }
			);
			tempRunId = exec.instanceId;

			const deadline = Date.now() + 25_000;
			while (Date.now() < deadline) {
				const q = await liveApi<{
					items: Array<{ id: string; workflowId: string; runId: string; requestId: string }>;
				}>('POST', '/api/runtime/operations/requests/query', { for: 'all', status: 'open' });
				const found = q.items.find((d) => d.runId === tempRunId);
				if (found) {
					tempDecision = found;
					targetDecisionId = found.id;
					break;
				}
				await new Promise((r) => setTimeout(r, 250));
			}
			expect(targetDecisionId).toBeTruthy();
		}

		await open(page, `/waiting?everyone=1&d=${encodeURIComponent(targetDecisionId)}`);
		await waitForRouteReady(page, page.getByTestId('decision-question'));
		await expect(page.getByTestId('hitl-side-preview')).toBeVisible();

		const iframe = page.getByTestId('hitl-side-preview-iframe');
		await expect(iframe).toBeVisible();
		await expect(iframe).toHaveAttribute('sandbox', '');
		await expect(iframe).toHaveAttribute('referrerpolicy', 'no-referrer');
		await expect(page.getByTestId('hitl-side-preview-loading')).toHaveCount(0);
		await iframe.evaluate(
			(el) =>
				new Promise<void>((resolve) => {
					const frame = el as HTMLIFrameElement;
					if (frame.contentDocument?.readyState === 'complete') {
						resolve();
						return;
					}
					const timer = setTimeout(resolve, 1000);
					frame.addEventListener(
						'load',
						() => {
							clearTimeout(timer);
							resolve();
						},
						{ once: true }
					);
				})
		);

		await auditWcag(page, page.getByTestId('hitl-side-preview'));
		await expectNoHorizontalOverflow(page);
		await page.screenshot({ path: screenshotPath('07-hitl-split.png') });
	} finally {
		if (tempDecision) {
			await liveApi(
				'POST',
				`/api/runtime/workflows/${encodeURIComponent(tempDecision.workflowId)}/instances/${encodeURIComponent(tempDecision.runId)}/actions/${encodeURIComponent(tempDecision.id)}/submit`,
				{
					operationId: crypto.randomUUID(),
					requestId: tempDecision.requestId,
					payload: { decision: 'approve' },
					note: 'E2E cleanup'
				}
			).catch(() => undefined);
		}
		if (tempWorkflowId) {
			await liveApi(
				'POST',
				`/api/runtime/workflows/${encodeURIComponent(tempWorkflowId)}/delete`,
				{}
			).catch(() => undefined);
		}
	}
});

test('08 · MCP Tool Browser (/connections/:id)', async ({ page }) => {
	const demo = await discoverDemo();
	await open(page, `/connections/${encodeURIComponent(demo.mcpConnectionId)}`);
	await waitForRouteReady(page, page.getByTestId('mcp-tools-section'));

	// Wait for tool list to finish loading (including any automatic rate-limit retry) with zero error banner
	await expect(page.getByTestId('mcp-tools-loading')).toHaveCount(0, { timeout: 20_000 });
	await expect(page.getByTestId('mcp-tools-refresh')).toBeVisible();
	await expect(page.getByTestId('mcp-tools-error')).toHaveCount(0);
	await expect(page.getByTestId('mcp-tools-list')).toBeVisible({ timeout: 10_000 });
	await expect(page.getByTestId('mcp-tool-row').first()).toBeVisible();
	await expect(page.getByTestId('mcp-tool-scope').first()).toHaveText(/Allowed|Blocked/);
	await expect(page.getByTestId('mcp-tool-test').first()).toBeVisible();

	await auditWcag(page, page.getByTestId('mcp-tools-section'));
	await expectNoHorizontalOverflow(page);
	await page.screenshot({ path: screenshotPath('08-mcp-tools.png') });
});

test('09 · Activity: Evals filter, two-card AI strip, and 16px vertical rhythm', async ({
	page
}) => {
	await open(page, '/activity?range=7d');
	await waitForRouteReady(page, page.getByTestId('activity-ai-strip'));

	await expect(page.getByRole('radio', { name: 'Evals' })).toBeVisible();
	await expect(page.getByTestId('activity-ai-usage-card')).toContainText('AI USAGE · LAST 7 DAYS');
	await expect(page.getByTestId('activity-ai-usage-line')).toContainText(/tokens/);
	await expect(page.getByTestId('activity-latest-eval-card')).toContainText('LATEST EVALUATION');

	// Verify exact 16px vertical rhythm (.rhythm-16): filter bar -> 16px -> AI strip -> 16px -> table
	const filterBox = await page.getByTestId('activity-filters').boundingBox();
	const stripBox = await page.getByTestId('activity-ai-strip').boundingBox();
	expect(filterBox).toBeTruthy();
	expect(stripBox).toBeTruthy();
	const gapFilterToStrip = Math.round(stripBox!.y - (filterBox!.y + filterBox!.height));
	expect(gapFilterToStrip).toBe(16);

	const tableRegion = page.getByRole('region', { name: 'Activity' });
	if ((await tableRegion.count()) > 0) {
		const tableBox = await tableRegion.boundingBox();
		expect(tableBox).toBeTruthy();
		const gapStripToTable = Math.round(tableBox!.y - (stripBox!.y + stripBox!.height));
		expect(gapStripToTable).toBe(16);
	}

	await auditWcag(page, page.getByTestId('activity-ai-strip'));
	await expectNoHorizontalOverflow(page);
	await page.screenshot({ path: screenshotPath('09-activity-usage.png') });

	// Also verify Evals filter toggles URL cleanly
	await page.getByRole('radio', { name: 'Evals' }).click();
	await expect(page).toHaveURL(/show=evals/);
});
