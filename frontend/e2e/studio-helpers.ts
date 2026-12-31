import { expect, type Locator, type Page } from '@playwright/test';
import { clearApiIntercepts, interceptApiStatus, routePermissions } from './helpers';

export { clearApiIntercepts, interceptApiStatus, routePermissions };

/**
 * Waits until the Studio workspace is rendered, all `[aria-busy="true"]` indicators settle,
 * and `document.fonts.ready` resolves.
 */
export async function waitForStudioReady(page: Page): Promise<void> {
	await page.getByTestId('studio-workspace').waitFor({ state: 'visible' });
	await page.waitForFunction(() => document.querySelectorAll('[aria-busy="true"]').length === 0);
	await page.evaluate(async () => {
		await document.fonts.ready;
	});
}

/** Navigates directly to a Studio route on the containerized server and waits for it to be ready. */
export async function openStudio(page: Page, path: string): Promise<void> {
	await page.goto(path);
	await waitForStudioReady(page);
}

/** Reloads the current Studio page and waits for it to be ready. */
export async function reloadStudio(page: Page): Promise<void> {
	await page.reload();
	await waitForStudioReady(page);
}

export interface ErrorListenerHandle {
	errors: string[];
	dispose: () => void;
}

export interface ErrorListenerOptions {
	allowConsolePatterns?: RegExp[];
	allowPageErrorPatterns?: RegExp[];
}

/**
 * Captures uncaught `pageerror` events and `console.error` logs on the page.
 * Optional regex allowlists permit explicit fault-injection tests to ignore expected logs.
 */
export function attachErrorListeners(
	page: Page,
	options: ErrorListenerOptions = {}
): ErrorListenerHandle {
	const errors: string[] = [];
	const allowConsole = options.allowConsolePatterns ?? [];
	const allowPageError = options.allowPageErrorPatterns ?? [];

	const onPageError = (err: Error) => {
		const text = err.stack ?? err.message;
		if (allowPageError.some((re) => re.test(text))) return;
		errors.push(`[pageerror] ${text}`);
	};

	const onConsole = (msg: { type: () => string; text: () => string }) => {
		if (msg.type() !== 'error') return;
		const text = msg.text();
		if (allowConsole.some((re) => re.test(text))) return;
		errors.push(`[console.error] ${text}`);
	};

	page.on('pageerror', onPageError);
	page.on('console', onConsole);

	return {
		errors,
		dispose: () => {
			page.off('pageerror', onPageError);
			page.off('console', onConsole);
		}
	};
}

// ---------------------------------------------------------------------------
// Dual-Mode API Helpers (executed in-page so MSW Service Worker intercepts)
// ---------------------------------------------------------------------------

export interface InPageFetchResult {
	status: number;
	ok: boolean;
	json: unknown;
	text: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
	return typeof value === 'object' && value !== null && !Array.isArray(value);
}

export function unwrapEnvelope(json: unknown): Record<string, unknown> {
	if (isRecord(json) && 'data' in json && isRecord(json.data)) {
		return json.data;
	}
	if (isRecord(json)) {
		return json;
	}
	return {};
}

export async function apiFetchInPage(
	page: Page,
	method: string,
	apiPath: string,
	body?: unknown
): Promise<InPageFetchResult> {
	if (!page.url() || page.url() === 'about:blank') {
		await bootstrapAppOrigin(page);
	}
	return page.evaluate(
		async ({ m, p, b }) => {
			const w = window as unknown as {
				__RUNTARA_CONFIG__?: { tenantId?: string; stripOrgId?: string; apiBaseUrl?: string };
			};
			const cfg = w.__RUNTARA_CONFIG__ ?? {};
			const strip = cfg.stripOrgId === 'true' || !cfg.tenantId;
			let resolved = p;
			if (!strip && cfg.tenantId && /^\/api\/(runtime|onboarding|live)\//.test(p)) {
				resolved = p.replace(
					/^\/api\/(runtime|onboarding|live)\//,
					(match) => `${match}${encodeURIComponent(cfg.tenantId ?? '')}/`
				);
			}
			const base = (cfg.apiBaseUrl ?? '').replace(/\/$/, '');
			const headers: Record<string, string> = {};
			if (b !== undefined) {
				headers['Content-Type'] = 'application/json';
			}
			const res = await fetch(`${base}${resolved}`, {
				method: m,
				credentials: 'include',
				headers,
				body: b !== undefined ? JSON.stringify(b) : undefined
			});
			const text = await res.text();
			let json: unknown = null;
			if (text) {
				try {
					json = JSON.parse(text) as unknown;
				} catch {
					json = null;
				}
			}
			return {
				status: res.status,
				ok: res.ok,
				json,
				text
			};
		},
		{ m: method, p: apiPath, b: body }
	);
}

/** Opens `/` once so the app origin and `/config.js` are loaded for subsequent in-page `fetch()` calls. */
export async function bootstrapAppOrigin(page: Page): Promise<void> {
	await page.goto('/');
	await page.locator('main, [data-testid="setup-page"]').first().waitFor({ state: 'visible' });
	await page.waitForFunction(() => document.querySelectorAll('[aria-busy="true"]').length === 0);
}

export interface CreateEmptyWorkflowOptions {
	name: string;
	description?: string;
}

export interface CreateLispWorkflowOptions {
	name: string;
	description?: string;
	lispSource: string;
	layoutSidecar?: Record<string, unknown>;
}

/**
 * Creates an empty workflow via `POST /api/runtime/workflows/create` and returns its `{ id }`.
 */
export async function createEmptyWorkflowViaApi(
	page: Page,
	opts: CreateEmptyWorkflowOptions
): Promise<{ id: string }> {
	const createRes = await apiFetchInPage(page, 'POST', '/api/runtime/workflows/create', {
		name: opts.name,
		description: opts.description ?? ''
	});
	if (!createRes.ok) {
		throw new Error(
			`POST /api/runtime/workflows/create failed (${createRes.status}): ${createRes.text}`
		);
	}
	const created = unwrapEnvelope(createRes.json);
	const id = typeof created.id === 'string' ? created.id : '';
	if (!id) {
		throw new Error(
			`POST /api/runtime/workflows/create did not return workflow id: ${createRes.text}`
		);
	}
	return { id };
}

/**
 * Attempts to update a workflow's `lispSource` via `POST /api/runtime/workflows/{id}/update`,
 * returning `res.ok` without throwing on 4xx/5xx responses.
 */
export async function tryUpdateLispSourceViaApi(
	page: Page,
	workflowId: string,
	lispSource: string
): Promise<boolean> {
	const res = await apiFetchInPage(
		page,
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(workflowId)}/update`,
		{ lispSource }
	);
	return res.ok;
}

/**
 * Creates a DSL 4.0 Lisp workflow via `POST /api/runtime/workflows/create` followed by
 * `POST /api/runtime/workflows/{id}/update` with `lispSource` and optional `layoutSidecar`.
 */
export async function createLispWorkflowViaApi(
	page: Page,
	opts: CreateLispWorkflowOptions
): Promise<{ id: string; version: number }> {
	const { id } = await createEmptyWorkflowViaApi(page, {
		name: opts.name,
		description: opts.description
	});

	const updatePayload: Record<string, unknown> = {
		lispSource: opts.lispSource
	};
	if (opts.layoutSidecar !== undefined) {
		updatePayload.layoutSidecar = opts.layoutSidecar;
	}

	const updateRes = await apiFetchInPage(
		page,
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(id)}/update`,
		updatePayload
	);
	if (!updateRes.ok) {
		throw new Error(
			`POST /api/runtime/workflows/${id}/update failed (${updateRes.status}): ${updateRes.text}`
		);
	}

	const updated = unwrapEnvelope(updateRes.json);
	let version = 1;
	const rawVersion =
		updated.version ??
		updated.currentVersionNumber ??
		(isRecord(updateRes.json)
			? (updateRes.json.version ?? updateRes.json.currentVersionNumber)
			: undefined);
	const parsedVersion = Number(rawVersion);
	if (Number.isFinite(parsedVersion) && parsedVersion > 0) {
		version = parsedVersion;
	}

	return { id, version };
}

/** Fetches a workflow record via `GET /api/runtime/workflows/{id}`. */
export async function getWorkflowViaApi(
	page: Page,
	workflowId: string
): Promise<Record<string, unknown>> {
	const res = await apiFetchInPage(
		page,
		'GET',
		`/api/runtime/workflows/${encodeURIComponent(workflowId)}`
	);
	if (!res.ok) {
		throw new Error(`GET /api/runtime/workflows/${workflowId} failed (${res.status}): ${res.text}`);
	}
	return unwrapEnvelope(res.json);
}

/**
 * Reads the stored (latest) source via `GET /api/runtime/workflows/{id}/source?includeSidecar=true`:
 * what the Studio's autosave writes with `PUT …/source`.
 */
export async function getWorkflowSourceViaApi(
	page: Page,
	workflowId: string
): Promise<{ source: string; version: number; layoutSidecarJson: unknown }> {
	const res = await apiFetchInPage(
		page,
		'GET',
		`/api/runtime/workflows/${encodeURIComponent(workflowId)}/source?includeSidecar=true`
	);
	if (!res.ok) {
		throw new Error(`GET /workflows/${workflowId}/source failed (${res.status}): ${res.text}`);
	}
	const data = unwrapEnvelope(res.json);
	return {
		source: typeof data.source === 'string' ? data.source : '',
		version: Number(data.version ?? 0),
		layoutSidecarJson: data.layoutSidecarJson ?? null
	};
}

/** Lists execution instances for a workflow via `GET /api/runtime/executions?workflowId=...`. */
export async function listExecutionsViaApi(
	page: Page,
	workflowId: string
): Promise<Array<Record<string, unknown>>> {
	const res = await apiFetchInPage(
		page,
		'GET',
		`/api/runtime/executions?workflowId=${encodeURIComponent(workflowId)}`
	);
	if (!res.ok) {
		throw new Error(
			`GET /api/runtime/executions?workflowId=${workflowId} failed (${res.status}): ${res.text}`
		);
	}
	const raw = res.json;
	const inner = unwrapEnvelope(raw);
	const candidates: unknown[] = [
		inner.content,
		inner.items,
		isRecord(raw) ? raw.content : undefined,
		isRecord(raw) ? raw.items : undefined,
		Array.isArray(raw) ? raw : undefined
	];
	for (const candidate of candidates) {
		if (Array.isArray(candidate)) {
			return candidate.filter(isRecord);
		}
	}
	return [];
}

/** Fetches available agents via `GET /api/runtime/agents`. */
export async function getAgentsViaApi(page: Page): Promise<Array<{ id: string; name: string }>> {
	const res = await apiFetchInPage(page, 'GET', '/api/runtime/agents');
	if (!res.ok) {
		throw new Error(`GET /api/runtime/agents failed (${res.status}): ${res.text}`);
	}
	const raw = res.json;
	const inner = unwrapEnvelope(raw);
	const list = Array.isArray(inner.agents)
		? inner.agents
		: isRecord(raw) && Array.isArray(raw.agents)
			? raw.agents
			: [];
	return list.filter(isRecord).map((a) => {
		const id = typeof a.id === 'string' ? a.id : '';
		const name = typeof a.name === 'string' ? a.name : id;
		return { id, name };
	});
}

/** Best-effort workflow deletion cleanup via `POST /api/runtime/workflows/{id}/delete`. */
export async function deleteWorkflowViaApi(page: Page, workflowId: string): Promise<void> {
	try {
		await apiFetchInPage(
			page,
			'POST',
			`/api/runtime/workflows/${encodeURIComponent(workflowId)}/delete`
		);
	} catch {
		/* best-effort cleanup */
	}
}

// ---------------------------------------------------------------------------
// Geometry & Layout Assertion Helpers
// ---------------------------------------------------------------------------

export interface Box {
	x: number;
	y: number;
	width: number;
	height: number;
}

/** Returns the bounding box of a locator, throwing a clear error if null/hidden. */
export async function boxOf(locator: Locator): Promise<Box> {
	await locator.waitFor({ state: 'visible' });
	const box = await locator.boundingBox();
	if (!box) {
		throw new Error('Expected element to have a non-null bounding box.');
	}
	return box;
}

/**
 * Collects bounding boxes of all visible matching nodes (excluding container boxes
 * `[data-testid="studio-node-container"]` that wrap children) and asserts zero pair overlaps.
 */
export async function assertNoNodeOverlap(locators: Locator): Promise<void> {
	const count = await locators.count();
	const items: Array<{ label: string; box: Box }> = [];

	for (let i = 0; i < count; i++) {
		const item = locators.nth(i);
		if (!(await item.isVisible())) continue;
		const testId = await item.getAttribute('data-testid');
		if (testId === 'studio-node-container') continue;
		const box = await item.boundingBox();
		if (!box || box.width <= 0 || box.height <= 0) continue;
		const nodeId = (await item.getAttribute('data-node-id')) ?? `#${i}`;
		items.push({ label: `${testId ?? 'node'}(${nodeId})`, box });
	}

	for (let i = 0; i < items.length; i++) {
		for (let j = i + 1; j < items.length; j++) {
			const a = items[i];
			const b = items[j];
			const separated =
				a.box.x + a.box.width <= b.box.x + 1 ||
				b.box.x + b.box.width <= a.box.x + 1 ||
				a.box.y + a.box.height <= b.box.y + 1 ||
				b.box.y + b.box.height <= a.box.y + 1;
			expect(
				separated,
				`Expected no overlap between ${a.label} ${JSON.stringify(a.box)} and ${b.label} ${JSON.stringify(b.box)}`
			).toBe(true);
		}
	}
}

// ---------------------------------------------------------------------------
// CodeMirror 6 & Studio Interaction Helpers
// ---------------------------------------------------------------------------

/** Reads the current text inside `[data-testid="studio-code-pane"] .cm-content`. */
export async function getCodeMirrorText(page: Page): Promise<string> {
	const content = page.getByTestId('studio-code-pane').locator('.cm-content').first();
	await content.waitFor({ state: 'visible' });
	return content.evaluate((el) => {
		const lines = Array.from(el.querySelectorAll('.cm-line'));
		if (lines.length > 0) {
			return lines.map((line) => line.textContent ?? '').join('\n');
		}
		return el.textContent ?? '';
	});
}

/**
 * Replaces the entire document inside `[data-testid="studio-code-pane"] .cm-content`.
 * Dispatches a paste event after selecting all so CodeMirror 6 updates cleanly without
 * bracket-auto-closing interference across Chromium, Firefox, and WebKit.
 */
export async function replaceCodeMirrorText(page: Page, nextSource: string): Promise<void> {
	const content = page.getByTestId('studio-code-pane').locator('.cm-content').first();
	await content.waitFor({ state: 'visible' });
	await content.click();
	await page.keyboard.press('ControlOrMeta+a');

	const pasted = await content.evaluate((el, text) => {
		const isFirefox = /Firefox\//i.test(navigator.userAgent);
		if (
			!isFirefox &&
			typeof DataTransfer !== 'undefined' &&
			typeof ClipboardEvent !== 'undefined'
		) {
			const dt = new DataTransfer();
			dt.setData('text/plain', text);
			const ev = new ClipboardEvent('paste', {
				bubbles: true,
				cancelable: true,
				clipboardData: dt
			});
			el.dispatchEvent(ev);
			if (ev.defaultPrevented) {
				return true;
			}
		}
		const cm = el as unknown as {
			cmTile?: {
				root?: {
					view?: {
						state: { doc: { length: number } };
						dispatch: (tr: unknown) => void;
					};
				};
			};
			cmView?: {
				view?: {
					state: { doc: { length: number } };
					dispatch: (tr: unknown) => void;
				};
			};
		};
		const view = cm.cmTile?.root?.view ?? cm.cmView?.view;
		if (view && typeof view.dispatch === 'function') {
			view.dispatch({
				changes: { from: 0, to: view.state.doc.length, insert: text },
				selection: { anchor: text.length },
				userEvent: 'input.paste'
			});
			return true;
		}
		return false;
	}, nextSource);

	if (!pasted || (await getCodeMirrorText(page)) !== nextSource) {
		await content.click();
		await page.keyboard.press('ControlOrMeta+a');
		await page.keyboard.insertText(nextSource);
	}
}

/** Opens the Studio header's ⋯ menu (`studio-more`) and returns the menu. */
export async function openStudioMoreMenu(page: Page): Promise<Locator> {
	const menu = page.getByTestId('studio-more-menu');
	if (!(await menu.isVisible())) {
		await page.getByTestId('studio-more').click();
	}
	await expect(menu).toBeVisible();
	return menu;
}

/** Closes the ⋯ menu when it is open. */
export async function closeStudioMoreMenu(page: Page): Promise<void> {
	const menu = page.getByTestId('studio-more-menu');
	if (await menu.isVisible()) {
		await page.keyboard.press('Escape');
		await expect(menu).toBeHidden();
	}
}

/** Picks an action (Format, Validate, Helpers) from the ⋯ menu. */
export async function studioMoreAction(
	page: Page,
	name: 'Format' | 'Validate' | 'Helpers'
): Promise<void> {
	const menu = await openStudioMoreMenu(page);
	await menu.getByRole('menuitem', { name, exact: true }).click();
}

/** Switches the Studio view (`Flow` | `Split` | `Code`) from the ⋯ menu. */
export async function setViewMode(page: Page, mode: 'Flow' | 'Split' | 'Code'): Promise<void> {
	const menu = await openStudioMoreMenu(page);
	await menu.getByRole('menuitemradio', { name: mode }).click();
	await expect(menu).toBeHidden();
	if (mode === 'Flow') {
		await expect(page.getByTestId('studio-code-pane')).toHaveCount(0);
	} else {
		await expect(page.getByTestId('studio-code-pane')).toBeVisible();
	}
	if (mode === 'Code') {
		await expect(page.getByTestId('studio-canvas')).toHaveCount(0);
	} else {
		await expect(page.getByTestId('studio-canvas')).toBeVisible();
	}
}

/** Sets `Show bindings` (a checkbox in the ⋯ menu) to the desired state. */
export async function toggleShowBindings(page: Page, enabled: boolean): Promise<void> {
	const menu = await openStudioMoreMenu(page);
	const item = menu.getByRole('menuitemcheckbox', { name: /Show bindings/i });
	const current = (await item.getAttribute('aria-checked')) === 'true';
	if (current !== enabled) {
		await item.click();
	}
	await expect(item).toHaveAttribute('aria-checked', String(enabled));
	await closeStudioMoreMenu(page);
}

/**
 * There is no Data-Flow switch any more: the canvas draws data flow only for the selected
 * (or hovered) step. `enabled = false` clears the selection so no data-flow edge is drawn;
 * `enabled = true` is a no-op (select a step to see its data flow).
 */
export async function toggleDataFlow(page: Page, enabled: boolean): Promise<void> {
	if (enabled) return;
	await page.keyboard.press('Escape');
	await page.mouse.move(0, 0);
}

/** The "Insert step" (+) button on a control edge; it is transparent until hovered. */
export function edgeInsertButtons(page: Page): Locator {
	return page.getByTestId('studio-edge-plus').getByRole('button', { name: /Insert step/i });
}

/** Opens the step picker from the nth "+" on the canvas lines. */
export async function openStepPicker(page: Page, index = 0): Promise<Locator> {
	const button = edgeInsertButtons(page).nth(index);
	await button.hover();
	await button.click();
	const picker = page.getByTestId('studio-step-picker');
	await expect(picker).toBeVisible();
	return picker;
}

/**
 * Picks a step in the open step picker by its words (e.g. "Value", "Wait for a while",
 * "Write to the log") and, when it asks for settings, fills them by label and adds it.
 */
export async function pickStep(
	page: Page,
	label: string | RegExp,
	settings: Record<string, string> = {}
): Promise<void> {
	const picker = page.getByTestId('studio-step-picker');
	await expect(picker).toBeVisible();
	const name = typeof label === 'string' ? new RegExp(`^${escapeRegExp(label)}$`, 'i') : label;
	await picker.getByRole('option', { name }).first().click();
	const add = picker.getByRole('button', { name: /^Add step$/ });
	// Steps that need nothing more are added straight away; the others ask for settings.
	await Promise.race([picker.waitFor({ state: 'hidden' }), add.waitFor({ state: 'visible' })]);
	if (await add.isVisible()) {
		for (const [field, value] of Object.entries(settings)) {
			await picker.getByLabel(field, { exact: true }).fill(value);
		}
		await add.click();
	}
}

/** Inserts a step through the nth "+" on the canvas lines. */
export async function insertStepViaPicker(
	page: Page,
	label: string | RegExp,
	settings: Record<string, string> = {},
	index = 0
): Promise<void> {
	await openStepPicker(page, index);
	await pickStep(page, label, settings);
	await expect(page.getByTestId('studio-step-picker')).toBeHidden();
}

function escapeRegExp(s: string): string {
	return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/** Waits for the Studio's autosave (PUT /source) to answer. */
export function waitForSourceSave(page: Page, workflowId?: string) {
	return page.waitForResponse(
		(res) =>
			res.request().method() === 'PUT' &&
			/\/workflows\/[^/]+\/source/.test(res.url()) &&
			(!workflowId || res.url().includes(`/workflows/${workflowId}/source`)),
		{ timeout: 15_000 }
	);
}

/**
 * Saves the draft now with Cmd/Ctrl+S (the editor's shortcut for what autosave does after a
 * pause) and waits for the `PUT …/source` it sends.
 */
export async function saveNow(page: Page, workflowId?: string): Promise<void> {
	const saved = waitForSourceSave(page, workflowId);
	await page.keyboard.press('ControlOrMeta+s');
	const res = await saved;
	expect(res.ok()).toBe(true);
}

/** The header's state line: 'Live · vN' or 'Editing draft of vN · … · Saved'. */
export function studioStateText(page: Page): Locator {
	return page.getByTestId('studio-state-text');
}

/** Waits until the draft is saved (the header says "Saved"). */
export async function expectDraftSaved(page: Page): Promise<void> {
	await expect(studioStateText(page)).toContainText('Saved', { timeout: 15_000 });
}

/**
 * Opens a collapsible section of the panel (e.g. "More", "If it fails", "Values in") when it
 * is closed, and returns the section.
 */
export async function openPanelSection(page: Page, title: string): Promise<Locator> {
	const section = page
		.getByTestId('studio-inspector')
		.locator(`section[data-panel-section="${title}"]`)
		.first();
	await section.waitFor({ state: 'visible' });
	const toggle = section.locator(':scope > button[aria-expanded]');
	if ((await toggle.count()) > 0 && (await toggle.getAttribute('aria-expanded')) === 'false') {
		await toggle.click();
		await expect(toggle).toHaveAttribute('aria-expanded', 'true');
	}
	return section;
}

/** Fills a panel field and leaves it: the panel applies what is typed on blur (no Apply). */
export async function fillAndApply(field: Locator, value: string): Promise<void> {
	await field.fill(value);
	await field.blur();
}

/** Selects a canvas node by its `data-node-id` inside `[data-testid="studio-canvas"]`. */
export async function selectCanvasNode(page: Page, nodeId: string): Promise<void> {
	const node = page.getByTestId('studio-canvas').locator(`[data-node-id="${nodeId}"]`).first();
	await node.waitFor({ state: 'visible' });
	const testId = await node.getAttribute('data-testid');
	if (testId === 'studio-node-container') {
		await node
			.locator('.studio-container-header button, button.studio-container-header')
			.first()
			.click();
		return;
	}
	await node.click();
}

/** Hovers over a canvas node by its `data-node-id` inside `[data-testid="studio-canvas"]`. */
export async function hoverCanvasNode(page: Page, nodeId: string): Promise<void> {
	const node = page.getByTestId('studio-canvas').locator(`[data-node-id="${nodeId}"]`).first();
	await node.waitFor({ state: 'visible' });
	await node.hover();
}

/** Opens the context menu on a canvas node via right-click. */
export async function openNodeContextMenu(page: Page, nodeId: string): Promise<void> {
	const node = page.getByTestId('studio-canvas').locator(`[data-node-id="${nodeId}"]`).first();
	await node.waitFor({ state: 'visible' });
	const testId = await node.getAttribute('data-testid');
	if (testId === 'studio-node-container') {
		const box = await boxOf(node);
		await node.click({
			button: 'right',
			position: {
				x: Math.min(24, Math.max(4, box.width / 4)),
				y: Math.min(16, Math.max(4, box.height / 4))
			}
		});
	} else {
		await node.click({ button: 'right' });
	}
	await page.getByTestId('studio-node-context-menu').waitFor({ state: 'visible' });
}

/**
 * Fills the Studio REPL input (`[data-testid="repl-input"]`), supporting native `<textarea>`/`<input>`,
 * nested fields, CodeMirror `.cm-content`, or generic contenteditable containers.
 */
export async function fillReplInput(page: Page, expr: string): Promise<void> {
	const input = page.getByTestId('repl-input');
	await input.waitFor({ state: 'visible' });
	const tag = await input.evaluate((el) => el.tagName.toLowerCase());
	if (tag === 'textarea' || tag === 'input') {
		await input.fill(expr);
		return;
	}
	const innerField = input.locator('textarea, input').first();
	if ((await innerField.count()) > 0) {
		await innerField.fill(expr);
		return;
	}
	const cm = input.locator('.cm-content').first();
	if ((await cm.count()) > 0) {
		await cm.click();
		await page.keyboard.press('ControlOrMeta+a');
		await page.keyboard.press('Backspace');
		await page.keyboard.insertText(expr);
		return;
	}
	await input.click();
	await page.keyboard.press('ControlOrMeta+a');
	await page.keyboard.press('Backspace');
	await page.keyboard.insertText(expr);
}

// ---------------------------------------------------------------------------
// Canonical DSL 4.0 `.clj` Workflow Fixtures
// ---------------------------------------------------------------------------

/**
 * Self-contained DSL 4.0 smoke workflow:
 * exercises `defn-` (before `defn run`), `inputs`, `state`, `variables`,
 * pure `let` chips (`tag`, `tax`, `total`), `wf/log`, `wf/set-state`, `wf/get-state`, `if`.
 */
export const SMOKE_LISP_SOURCE = `(ns e2e.studio-smoke
  (:require [runtara.core :as wf]
            [runtara.string :as str]))

(def config
  {:name "E2E Studio Smoke"
   :description "Canonical DSL 4.0 smoke workflow"
   :durable true
   :inputs {:orderId {:type :string :required true}
            :amount {:type :number :required true}}
   :state {:stage {:type :string :enum ["new" "processed"]}}
   :variables {:taxRate {:type :number :value 0.1}}})

(defn- format-tag [order-id]
  (str/upper-case (str/trim order-id)))

(defn run [data {:keys [variables]}]
  (let [tag (format-tag (:orderId data))
        tax (* (:amount data) (:taxRate variables))
        total (+ (:amount data) tax)
        _ ^{:id "log-total"} (wf/log :info (str "Order " tag " total=" total))
        _ ^{:id "mark-processed"} (wf/set-state {:stage "processed"})
        st (wf/get-state)]
    (if (>= total 100)
      {:tag tag :tier "high" :total total :stage (:stage st)}
      {:tag tag :tier "std" :total total :stage (:stage st)})))
`;

/**
 * DSL 4.0 containers showcase covering `if`, `cond`, `case` (bare default),
 * futures (`future`/`@`), `mapv`/`map-indexed` splits, `loop`, `wf/try` (with `:transient` / `:else`),
 * `wf/wait-for-signal` with `:on-wait`, `wf/delay`, and `wf/fail`.
 */
export const CONTAINERS_LISP_SOURCE = `(ns e2e.containers-showcase
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Containers Showcase"
   :description "Structured layout containers and branching showcase"
   :durable true
   :inputs {:mode {:type :string :required true}
            :amount {:type :number :required true}
            :items {:type :array :required true}}})

(defn run [data]
  (let [tier (cond
               (>= (:amount data) 1000)
               (do
                 ^{:id "cond-enterprise-log"} (wf/log :info "Enterprise tier")
                 "enterprise")
               (>= (:amount data) 100) "pro"
               :else "starter")
        par (let [branchA (future (do ^{:id "par-log-a"} (wf/log :info "Parallel A") {:a 1})) branchB (future (do ^{:id "par-delay-b"} (wf/delay 100) {:b 2}))] {:branchA @branchA :branchB @branchB})
        split-res ^{:id "split-items" :parallelism 2} (map-indexed (fn [idx item] (do ^{:id "split-log"} (wf/log :info (str "Split item " idx)) {:item item :idx idx})) (:items data))
        while-res ^{:id "poll-loop" :timeout-ms 10000} (loop [prev nil idx 0] (if (and (< idx 3) (< idx 2)) (recur (do ^{:id "while-delay"} (wf/delay 50) {:iter idx}) (inc idx)) prev))
        try-res (try
                  (fn []
                    ^{:id "try-log"} (wf/log :info "Inside try")
                    {:ok true})
                  (fn [err]
                    (cond
                      (= (:category err) "transient")
                      (do
                        ^{:id "catch-transient"} (wf/log :warning (str "Transient: " (:message err)))
                        {:ok false :recovered true})
                      :else
                      (fail {:category :permanent
                                :code "CONTAINER_FATAL"
                                :message (str "Fatal: " (:message err))
                                :severity :error
                                :name "Fatal container error"}))))
        sig ^{:id "approval-gate"
               :on-wait (fn [signal]
                          ^{:id "on-wait-log"} (wf/log :info (str "Waiting signal " signal)))} (wf/wait-for-signal
              {:timeout-ms 60000
               :response-schema {:approved {:type :boolean :required true}}})]
    (case (:mode data)
      "fast" (if (= tier "enterprise")
               {:mode "fast" :tier tier :par par :split split-res :while while-res :try try-res :sig sig}
               {:mode "fast-std" :tier tier :sig sig})
      "abort" (fail {:category :permanent
                        :code "ABORTED"
                        :message "Workflow aborted"
                        :name "Abort the run"})
      {:mode "default" :tier tier :par par :sig sig})))
`;

/**
 * Non-parking DSL 4.0 containers fixture for live runtime execution (`T2-F13-02`):
 * uses `:durable true`, declared `:state` keys, and synchronous runtime-tracked
 * `wf/set-state`/`wf/get-state` steps inside futures, splits, loops, and `wf/try`
 * so all container and nested step IDs emit `step_debug_start`/`end` events without parking.
 */
export const CONTAINERS_EXECUTION_LISP_SOURCE = `(ns e2e.containers-execution
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Containers Execution"
   :description "Non-parking containers showcase with runtime-tracked state steps"
   :durable true
   :inputs {:mode {:type :string :required true}
            :amount {:type :number :required true}
            :items {:type :array :required true}}
   :state {:branchA {:type :string}
           :branchB {:type :string}
           :lastItem {:type :string}
           :loopIter {:type :integer}}})

(defn run [data]
  (let [tier (cond
               (>= (:amount data) 1000) "enterprise"
               (>= (:amount data) 100) "pro"
               :else "starter")
        par (let [branchA (future (do ^{:id "par-state-a"} (wf/set-state {:branchA "done"}) {:a 1})) branchB (future (do ^{:id "par-state-b"} (wf/set-state {:branchB "done"}) {:b 2}))] {:branchA @branchA :branchB @branchB})
        split-res ^{:id "split-items" :parallelism 2} (map-indexed (fn [idx item] (do ^{:id "split-state"} (wf/set-state {:lastItem item}) {:item item :idx idx})) (:items data))
        while-res ^{:id "poll-loop" :timeout-ms 10000} (loop [prev nil idx 0] (if (and (< idx 3) (< idx 2)) (recur (do ^{:id "while-state"} (wf/set-state {:loopIter idx}) {:iter idx}) (inc idx)) prev))
        try-res (try
                  (fn []
                    ^{:id "try-get"} (wf/get-state {}))
                  (fn [err]
                    (cond
                      (= (:category err) "transient")
                      (do
                        ^{:id "catch-transient"} (wf/log :warning (str "Transient: " (:message err)))
                        {:ok false :recovered true})
                      :else
                      (fail {:category :permanent
                                :code "CONTAINER_FATAL"
                                :message (str "Fatal: " (:message err))
                                :severity :error
                                :name "Fatal container error"}))))]
    (case (:mode data)
      "fast" {:mode "fast" :tier tier :par par :split split-res :while while-res :try try-res}
      "abort" (fail {:category :permanent
                        :code "ABORTED"
                        :message "Workflow aborted"
                        :name "Abort the run"})
      {:mode "default" :tier tier :par par :try try-res})))
`;

/**
 * DSL 4.0 data-flow & lexical shadowing showcase covering:
 * - `let` destructuring (`{:keys [a b] :or {b 10}}`, `[head & tail]`)
 * - lexical shadowing (`x` shadowed by inner `x`)
 * - transitive pure bindings (`x -> y -> z`)
 * - futures branch key attribution (`(:a res)`)
 * - `wf/set-state` -> `wf/get-state`
 */
export const DATAFLOW_SHADOWING_LISP_SOURCE = `(ns e2e.dataflow-shadowing
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Dataflow Shadowing"
   :description "Destructuring, lexical shadowing, transitive bindings, parallel branch attribution, and state flow"
   :durable true
   :inputs {:payload {:type :object :required true}
            :items {:type :array :required true}}
   :state {:summary {:type :string}}})

(defn run [data]
  (let [{:keys [a b] :or {b 10}} (:payload data)
        [head & tail] (:items data)
        x (+ a b)
        y (* x 2)
        z (+ y 1)
        res (let [branch-a (future (do ^{:id "df-log-a"} (wf/log :info (str "Branch A " head)) {:val z})) branch-b (future (do ^{:id "df-log-b"} (wf/log :info (str "Branch B " (count tail))) {:sum (+ a b)}))] {:a @branch-a :b @branch-b})
        a-out (:a res)
        x (+ (:val a-out) 100)
        _ ^{:id "df-set-state"} (wf/set-state {:summary (str "x=" x ",b=" (:sum (:b res)))})
        st (wf/get-state)]
    {:x x
     :z z
     :head head
     :tail tail
     :summary (:summary st)}))
`;

/** Minimal single-expression workflow for testing auto-wrapping in `(let [...])` and empty `let` unwrapping. */
export const MINIMAL_SINGLE_EXPR_LISP_SOURCE = `(ns e2e.minimal-single-expr
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Minimal Single Expr"})

(defn run [data]
  ^{:id "log-1"} (wf/log :info "hello"))
`;

/** Deliberately malformed Clojure syntax (unclosed parenthesis) for `"Syntax error — canvas paused"`. */
export const INVALID_SYNTAX_LISP_SOURCE = `(ns e2e.invalid-syntax
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Invalid Syntax"})

(defn run [data]
  ^{:id "log-1"} (wf/log :info "unclosed"
`;

/**
 * Valid syntax containing unsupported Clojure forms (`(atom 0)` triggers parse-stage `L010`;
 * `wf/error` triggers `L015` when reached).
 */
export const SEMANTIC_DIAGNOSTIC_LISP_SOURCE = `(ns e2e.semantic-diagnostic
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Semantic Diagnostic"})

(defn run [data]
  (let [counter (atom 0)]
    (wf/error {:category :permanent
               :code "BAD_PRIMITIVE"
               :message (str "Count: " counter)
               :id "bad-err"})))
`;

/** Parse-valid workflow triggering validator `E135` linked to `FlowNode` `id = "bad-state"`. */
export const VALIDATION_DIAGNOSTIC_LISP_SOURCE = `(ns e2e.validation-diagnostic
  (:require [runtara.core :as wf]))

(def config
  {:name "E2E Validation Diagnostic"
   :durable true
   :state {:stage {:type :string}}})

(defn run [data]
  (let [_ ^{:id "bad-state"} (wf/set-state {:undeclared "x"})]
    {:ok true}))
`;
