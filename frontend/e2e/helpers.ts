import { expect, type Locator, type Page, type Route } from '@playwright/test';
import { mkdirSync, readFileSync, rmdirSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type { Decision, LimitName, Me, MemberRole, Permission } from '../src/lib/api/types';
import { getApiBaseUrl, MANIFEST_PATH, type SeedManifest } from './seed';

export type { SeedManifest };

let cachedManifest: { mtimeMs?: number; data: SeedManifest } | null = null;

/** Loads the server-generated IDs written by `e2e/seed.ts` (`e2e/.seed-manifest.json`). */
export function loadManifest(): SeedManifest {
	const raw = readFileSync(MANIFEST_PATH, 'utf8');
	const parsed = JSON.parse(raw) as SeedManifest;
	cachedManifest = { data: parsed };
	return parsed;
}

export function apiBaseUrl(): string {
	return cachedManifest?.data.apiBaseUrl ?? getApiBaseUrl();
}

/** Direct Node-side HTTP request to the containerized `runtara-server` API. */
export async function apiFetch<T = unknown>(
	method: string,
	apiPath: string,
	body?: unknown,
	headers: Record<string, string> = {}
): Promise<T> {
	const url = apiPath.startsWith('http') ? apiPath : `${apiBaseUrl()}${apiPath}`;
	const res = await fetch(url, {
		method,
		headers: {
			...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
			...headers
		},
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

// ---------------------------------------------------------------------------
// Live SSE topic tracking (observes PUT /api/live/clients/*/topics)
// ---------------------------------------------------------------------------

const pageTopicMap = new WeakMap<Page, Map<string, string[]>>();
const pageTopicTracked = new WeakSet<Page>();

function ensureTopicTracking(page: Page): void {
	if (pageTopicTracked.has(page)) return;
	pageTopicTracked.add(page);
	const byClient = new Map<string, string[]>();
	pageTopicMap.set(page, byClient);

	page.on('request', (req) => {
		if (req.method() !== 'PUT') return;
		const m = /\/api\/live\/clients\/([^/]+)\/topics(?:\?|$)/.exec(req.url());
		if (!m) return;
		try {
			const payload = req.postDataJSON() as { topics?: unknown } | null;
			if (payload && Array.isArray(payload.topics)) {
				byClient.set(decodeURIComponent(m[1]), payload.topics.map(String));
			}
		} catch {
			/* ignore malformed bodies */
		}
	});
	page.on('framenavigated', (frame) => {
		if (frame === page.mainFrame()) {
			// Full document navigation creates a fresh clientId; clear stale clientIds.
			byClient.clear();
		}
	});
}

/** The live topics the page holds on the server right now. */
export function topicsHeld(page: Page): Promise<string[]> {
	const byClient = pageTopicMap.get(page);
	if (!byClient) return Promise.resolve([]);
	return Promise.resolve([...byClient.values()].flat());
}

// ---------------------------------------------------------------------------
// Navigation & UI helpers
// ---------------------------------------------------------------------------

/** Opens a route against the live containerized console and waits for the app shell. */
export async function open(page: Page, routePath: string) {
	ensureTopicTracking(page);
	await page.goto(routePath);
	await page.locator('main, [data-testid="setup-page"]').first().waitFor({ state: 'visible' });
}

/** Reloads the current page and waits for the app shell. */
export async function reload(page: Page) {
	ensureTopicTracking(page);
	await page.reload();
	await page.locator('main, [data-testid="setup-page"]').first().waitFor({ state: 'visible' });
}

export async function number(page: Page, testid: string): Promise<number> {
	return Number(await page.getByTestId(testid).locator('[data-value]').getAttribute('data-value'));
}

/**
 * Opens the New space dialog. A click that lands before the page is ready does nothing,
 * so it clicks again until the dialog is there.
 */
export async function openNewSpace(page: Page) {
	const dialog = page.getByRole('dialog', { name: 'New space' });
	await expect(async () => {
		if (!(await dialog.isVisible())) await page.getByTestId('new-space').click();
		await expect(dialog).toBeVisible({ timeout: 1000 });
	}).toPass({ timeout: 15_000 });
	return dialog;
}

/** Waits until a route's content locator is visible, no busy indicators remain, and fonts are ready. */
export async function waitForRouteReady(page: Page, ready: Locator): Promise<void> {
	await ready.first().waitFor({ state: 'visible' });
	await page.waitForFunction(() => document.querySelectorAll('[aria-busy="true"]').length === 0);
	await page.evaluate(async () => {
		await document.fonts.ready;
	});
}

/** Injects runtime console config (`window.__RUNTARA_CONFIG__`) before `config.js` and Svelte boot. */
export async function withRuntimeConfig(
	page: Page,
	config: Record<string, unknown>
): Promise<void> {
	await page.addInitScript((cfg) => {
		const w = window as unknown as { __RUNTARA_CONFIG__?: Record<string, unknown> };
		w.__RUNTARA_CONFIG__ = Object.assign(w.__RUNTARA_CONFIG__ ?? {}, cfg);
	}, config);
}

// ---------------------------------------------------------------------------
// Native Playwright `page.route(...)` fault, permission & UI-state injection
// ---------------------------------------------------------------------------

type RegisteredRoute = {
	pattern: Parameters<Page['route']>[0];
	handler: (route: Route) => Promise<void> | void;
};

const pageRoutes = new WeakMap<Page, RegisteredRoute[]>();

function corsHeaders(route: Route, extra: Record<string, string> = {}): Record<string, string> {
	const reqHeaders = route.request().headers();
	const origin = reqHeaders.origin || 'http://127.0.0.1:14173';
	return {
		'access-control-allow-origin': origin,
		'access-control-allow-credentials': 'true',
		'access-control-allow-methods': 'GET, POST, PUT, PATCH, DELETE, OPTIONS',
		'access-control-allow-headers':
			reqHeaders['access-control-request-headers'] || 'content-type, authorization, last-event-id',
		'access-control-expose-headers': 'live-cursor',
		...extra
	};
}

async function addTrackedRoute(
	page: Page,
	pattern: Parameters<Page['route']>[0],
	handler: (route: Route) => Promise<void> | void
): Promise<void> {
	const list = pageRoutes.get(page) ?? [];
	list.push({ pattern, handler });
	pageRoutes.set(page, list);
	await page.route(pattern, handler);
}

/**
 * Intercepts matching API requests via Playwright's native `page.route(...)` (with CORS headers
 * for cross-origin calls to the containerized `runtara-server`). Safe to call before or after `open()`.
 */
export async function interceptApiStatus(
	page: Page,
	urlPart: string,
	status: number,
	body?: unknown,
	method?: string
): Promise<void> {
	const wantedMethod = method?.toUpperCase();
	const payload =
		body === undefined ? { success: false, error: 'simulated', message: 'Simulated error.' } : body;

	const handler = async (route: Route) => {
		const req = route.request();
		const url = req.url();
		let pathname: string;
		try {
			pathname = new URL(url).pathname;
		} catch {
			pathname = url;
		}
		const matchesUrl =
			urlPart === '/api/runtime/me' ? pathname === '/api/runtime/me' : url.includes(urlPart);
		if (!matchesUrl) {
			await route.fallback();
			return;
		}
		if (req.method() === 'OPTIONS') {
			await route.fulfill({ status: 204, headers: corsHeaders(route) });
			return;
		}
		if (wantedMethod && req.method().toUpperCase() !== wantedMethod) {
			await route.fallback();
			return;
		}
		if (status === 204) {
			await route.fulfill({ status: 204, headers: corsHeaders(route) });
			return;
		}
		await route.fulfill({
			status,
			headers: corsHeaders(route, { 'content-type': 'application/json' }),
			body: JSON.stringify(payload)
		});
	};

	await addTrackedRoute(page, '**/*', handler);
}

/** Removes all routes registered via `interceptApiStatus`, `routePermissions`, etc. on this page. */
export async function clearApiIntercepts(page: Page): Promise<void> {
	const list = pageRoutes.get(page);
	if (!list?.length) return;
	for (const entry of list) {
		await page.unroute(entry.pattern, entry.handler);
	}
	list.length = 0;
}

const ALL_PERMISSIONS: Permission[] = [
	'workflow:read',
	'workflow:create',
	'workflow:update',
	'workflow:delete',
	'workflow:execute',
	'workflow:folder_rename',
	'invocation_history:read',
	'trigger:read',
	'trigger:create',
	'trigger:update',
	'trigger:delete',
	'connection:read',
	'connection:create',
	'connection:update',
	'connection:delete',
	'database:read',
	'database:create',
	'database:update',
	'database:delete',
	'analytics:read',
	'user_management:access'
];

const ROLE_PERMISSIONS: Record<MemberRole, Permission[]> = {
	owner: ALL_PERMISSIONS,
	admin: ALL_PERMISSIONS,
	member: ALL_PERMISSIONS.filter((p) => p !== 'user_management:access'),
	viewer: [
		'workflow:read',
		'invocation_history:read',
		'trigger:read',
		'connection:read',
		'database:read',
		'analytics:read'
	]
};

/**
 * Overrides `/api/runtime/me` via `page.route` to test role/permission UI gating without
 * requiring an OIDC IdP. Real server-enforced RBAC is covered by `e2e-live/users.mjs`.
 */
export async function routePermissions(
	page: Page,
	role: MemberRole,
	override?: Partial<Record<Permission, 'allow' | 'own'>>
): Promise<void> {
	const perms: Partial<Record<Permission, 'allow' | 'own'>> = {};
	if (override) {
		Object.assign(perms, override);
	} else {
		for (const p of ROLE_PERMISSIONS[role]) {
			perms[p] = 'allow';
		}
	}
	const handler = async (route: Route) => {
		const req = route.request();
		let pathname: string;
		try {
			pathname = new URL(req.url()).pathname;
		} catch {
			pathname = req.url();
		}
		if (pathname !== '/api/runtime/me') {
			await route.fallback();
			return;
		}
		if (req.method() === 'OPTIONS') {
			await route.fulfill({ status: 204, headers: corsHeaders(route) });
			return;
		}
		const realRes = await route.fetch();
		const realMe = (await realRes.json()) as Me;
		const patched: Me = {
			...realMe,
			role,
			permissions: perms
		};
		await route.fulfill({
			status: 200,
			headers: corsHeaders(route, { 'content-type': 'application/json' }),
			body: JSON.stringify(patched)
		});
	};
	await addTrackedRoute(page, '**/api/runtime/me', handler);
}

const maintenanceRoutes = new WeakMap<Page, RegisteredRoute>();

/** Simulates server maintenance (503 on `/api/**`) or clears it. */
export async function routeMaintenance(page: Page, on: boolean): Promise<void> {
	const existing = maintenanceRoutes.get(page);
	if (existing) {
		await page.unroute(existing.pattern, existing.handler);
		maintenanceRoutes.delete(page);
	}
	if (!on) return;
	const pattern = '**/api/**';
	const handler = async (route: Route) => {
		if (route.request().method() === 'OPTIONS') {
			await route.fulfill({ status: 204, headers: corsHeaders(route) });
			return;
		}
		await route.fulfill({
			status: 503,
			headers: corsHeaders(route, { 'content-type': 'application/json' }),
			body: JSON.stringify({
				success: false,
				error: 'unavailable',
				message: 'Runtara is being updated.'
			})
		});
	};
	maintenanceRoutes.set(page, { pattern, handler });
	await page.route(pattern, handler);
}

/** Overrides `GET /health` to test version-mismatch notices. */
export async function routeServerVersion(page: Page, version: string): Promise<void> {
	const handler = async (route: Route) => {
		if (route.request().method() === 'OPTIONS') {
			await route.fulfill({ status: 204, headers: corsHeaders(route) });
			return;
		}
		await route.fulfill({
			status: 200,
			headers: corsHeaders(route, { 'content-type': 'application/json' }),
			body: JSON.stringify({ status: 'healthy', version })
		});
	};
	await addTrackedRoute(page, '**/health', handler);
}

/** Simulates a `LIMIT_EXCEEDED` refusal on a matching endpoint. */
export async function routeLimitExceeded(
	page: Page,
	urlPart: string,
	limit: LimitName,
	maximum: number,
	opts: { status?: 403 | 429; retryAfterSeconds?: number; method?: string } = {}
): Promise<void> {
	const status = opts.status ?? (opts.retryAfterSeconds !== undefined ? 429 : 403);
	await interceptApiStatus(
		page,
		urlPart,
		status,
		{
			code: 'LIMIT_EXCEEDED',
			error: 'LIMIT_EXCEEDED',
			limit,
			maximum,
			...(opts.retryAfterSeconds !== undefined ? { retryAfterSeconds: opts.retryAfterSeconds } : {})
		},
		opts.method
	);
}

const liveDropState = new WeakMap<
	Page,
	{ dropped: boolean; forgetNext: boolean; routes: RegisteredRoute[] }
>();

/**
 * Drops `/api/live/stream*` so the browser enters the reconnecting state.
 * Pass `{ forget: true }` to simulate server subscription loss (the next `ready` event
 * forces `resumed: false` so the client performs a full resync refetch on reconnect).
 */
export async function routeDropLiveStream(
	page: Page,
	opts: { forget?: boolean } = {}
): Promise<void> {
	let state = liveDropState.get(page);
	if (!state) {
		const routes: RegisteredRoute[] = [];
		state = { dropped: true, forgetNext: Boolean(opts.forget), routes };
		liveDropState.set(page, state);

		const streamHandler = async (route: Route) => {
			const s = liveDropState.get(page);
			if (s?.dropped) {
				await route.abort('connectionreset');
				return;
			}
			if (s?.forgetNext) {
				s.forgetNext = false;
				// Strip `lastEventId` so the real server treats the client as fresh (`resumed: false`)
				// and the console performs a full scope refetch.
				const u = new URL(route.request().url());
				u.searchParams.delete('lastEventId');
				const headers = { ...route.request().headers() };
				delete headers['last-event-id'];
				await route.continue({ url: u.toString(), headers });
				return;
			}
			await route.continue();
		};
		const streamRoute: RegisteredRoute = { pattern: '**/api/live/stream*', handler: streamHandler };
		routes.push(streamRoute);
		await page.route(streamRoute.pattern, streamRoute.handler);
	} else {
		state.dropped = true;
		if (opts.forget) state.forgetNext = true;
	}
	// Force any currently-open stream in the browser to drop immediately by toggling offline->online
	// or letting the page's fetch abort via CDP offline pulse.
	await page.context().setOffline(true);
	await new Promise((r) => setTimeout(r, 100));
	await page.context().setOffline(false);
}

/** Restores `/api/live/stream*` after `routeDropLiveStream`. */
export async function restoreLiveStream(page: Page): Promise<void> {
	const state = liveDropState.get(page);
	if (!state) return;
	state.dropped = false;
	// Nudge the client's `online` listener so reconnect happens immediately instead of waiting for backoff.
	await page.evaluate(() => window.dispatchEvent(new Event('online'))).catch(() => undefined);
}

// ---------------------------------------------------------------------------
// Real backend workflow / run / decision / trigger / MCP drivers
// ---------------------------------------------------------------------------

/** Executes a workflow via `POST /api/runtime/workflows/{id}/execute` and returns the new run ID. */
export async function startRun(
	workflowId: string,
	inputs: Record<string, unknown> = {},
	opts: { parentInstanceId?: string } = {}
): Promise<string> {
	const res = await apiFetch<{ instanceId?: string; id?: string }>(
		'POST',
		`/api/runtime/workflows/${encodeURIComponent(workflowId)}/execute`,
		{
			inputs: { data: inputs, variables: {} },
			...(opts.parentInstanceId ? { parentInstanceId: opts.parentInstanceId } : {})
		}
	);
	const runId = res.instanceId ?? res.id;
	if (!runId) {
		throw new Error(`startRun(${workflowId}) returned no instanceId: ${JSON.stringify(res)}`);
	}
	return runId;
}

/** Polls `GET /api/runtime/workflows/instances/{runId}` until `status` matches `expected`. */
export async function waitForRunStatus(
	runId: string,
	expected: string | string[],
	timeoutMs = 30_000
): Promise<{ id: string; status: string; decisionId?: string | null }> {
	const wanted = Array.isArray(expected) ? expected : [expected];
	const deadline = Date.now() + timeoutMs;
	let lastStatus = '';
	while (Date.now() < deadline) {
		const run = await apiFetch<{ id: string; status: string; decisionId?: string | null }>(
			'GET',
			`/api/runtime/workflows/instances/${encodeURIComponent(runId)}`
		);
		lastStatus = run.status;
		if (wanted.includes(run.status)) return run;
		await new Promise((r) => setTimeout(r, 200));
	}
	throw new Error(
		`Timed out waiting for run ${runId} to reach ${wanted.join('|')} (last status: ${lastStatus})`
	);
}

/** Polls open decisions until the decision belonging to `runId` appears. */
export async function waitForDecisionForRun(runId: string, timeoutMs = 20_000): Promise<Decision> {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		const res = await apiFetch<{ items: Decision[] }>(
			'POST',
			'/api/runtime/operations/requests/query',
			{ for: 'all', status: 'open' }
		);
		const found = res.items.find((d) => d.runId === runId);
		if (found) return found;
		await new Promise((r) => setTimeout(r, 200));
	}
	throw new Error(`Timed out waiting for open decision for run ${runId}`);
}

/** Submits a real decision answer via `POST /api/runtime/workflows/{wfId}/instances/{runId}/actions/{id}/submit`. */
export async function answerDecision(
	decision: Pick<Decision, 'id' | 'workflowId' | 'runId' | 'requestId'>,
	payload: Record<string, unknown>,
	note?: string
): Promise<void> {
	const operationId = crypto.randomUUID();
	const body = {
		operationId,
		requestId: decision.requestId,
		payload,
		...(note ? { note } : {})
	};
	const apiPath = `/api/runtime/workflows/${encodeURIComponent(decision.workflowId)}/instances/${encodeURIComponent(decision.runId)}/actions/${encodeURIComponent(decision.id)}/submit`;
	const deadline = Date.now() + 15_000;
	while (true) {
		const res = await fetch(`${apiBaseUrl()}${apiPath}`, {
			method: 'POST',
			headers: { 'Content-Type': 'application/json' },
			body: JSON.stringify(body)
		});
		if (res.ok) return;
		const text = await res.text();
		if (res.status === 503 && Date.now() < deadline) {
			await new Promise((r) => setTimeout(r, 300));
			continue;
		}
		throw new Error(`POST ${apiPath} failed (${res.status}): ${text}`);
	}
}

/**
 * Advances a `wf_controllable` ("Process vendor bill") run to either `completed` (`"ok"`)
 * or `failed` (`"fail"`) by answering its real `wf/wait-for-signal` step.
 */
export async function advanceControllableRun(runId: string, outcome: 'ok' | 'fail'): Promise<void> {
	const decision = await waitForDecisionForRun(runId);
	await answerDecision(decision, { outcome });
	await waitForRunStatus(runId, outcome === 'ok' ? 'completed' : 'failed');
}

/** Sends a real MCP JSON-RPC `initialize` request authenticated with `apiKey` to trigger `onboarding.ai_tool.connected`. */
export async function sendMcpInitialize(apiKey: string): Promise<void> {
	const res = await fetch(`${apiBaseUrl()}/mcp`, {
		method: 'POST',
		headers: {
			'Content-Type': 'application/json',
			Accept: 'application/json, text/event-stream',
			Authorization: `Bearer ${apiKey}`
		},
		body: JSON.stringify({
			jsonrpc: '2.0',
			id: 1,
			method: 'initialize',
			params: {
				protocolVersion: '2025-03-26',
				capabilities: {},
				clientInfo: { name: 'runtara-e2e', version: '1.0.0' }
			}
		})
	});
	if (!res.ok) {
		const text = await res.text();
		throw new Error(`POST /mcp initialize failed (${res.status}): ${text}`);
	}
}

/** Lists all invocation triggers from the live server. */
export async function listTriggers(): Promise<
	Array<{ id: string; status?: string; workflow_id?: string | null; name?: string }>
> {
	return apiFetch('GET', '/api/runtime/triggers');
}

/** Triggers a sample payload on a listening start via `POST /api/runtime/triggers/{id}/sample`. */
export async function triggerSample(triggerId: string): Promise<void> {
	await apiFetch('POST', `/api/runtime/triggers/${encodeURIComponent(triggerId)}/sample`, {});
}

// ---------------------------------------------------------------------------
// Cross-worker lock for `seeded-serial` specs (guarantees exclusivity even if `--workers > 1`)
// ---------------------------------------------------------------------------

const LOCK_DIR = path.join(os.tmpdir(), 'runtara-frontend-e2e-serial.lock');

export async function acquireSerialLock(timeoutMs = 220_000): Promise<void> {
	const deadline = Date.now() + timeoutMs;
	while (Date.now() < deadline) {
		try {
			mkdirSync(LOCK_DIR);
			return;
		} catch (err) {
			if ((err as NodeJS.ErrnoException).code !== 'EEXIST') throw err;
			await new Promise((r) => setTimeout(r, 100));
		}
	}
	throw new Error(`Timed out waiting for E2E serial lock at ${LOCK_DIR}`);
}

export function releaseSerialLock(): void {
	try {
		rmdirSync(LOCK_DIR);
	} catch {
		/* ignore */
	}
}
