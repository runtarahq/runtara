// The console's HTTP client for the Core and Onboarding APIs (13-api.md).
// Every call returns its data and the Live-Cursor the data already includes.
// Existing runtime endpoints are backed by the OpenAPI-generated RuntimeApi client.
import { withTenant } from '#lib/app/access.js';
import { limitNotice } from '#lib/app/limits.js';
import {
	Api as RuntimeApi,
	type CreateApiKeyRequest,
	type HttpResponse,
	type QueryOperationRequests,
	type UpdateWorkflowRequest
} from './generated/RuntaraRuntimeApi';
import type * as T from './types';
import { tidyDecision, tidyQuestion } from '#lib/domain/decision-words.js';

export type * as RuntimeApiTypes from './generated/RuntaraRuntimeApi';

export class ApiRequestError extends Error {
	constructor(
		readonly status: number,
		readonly code: string,
		message: string,
		/** The error response body, for errors that carry data (e.g. a 409 source_conflict). */
		readonly body?: unknown
	) {
		super(plainRefusal(status, message));
	}
}

/**
 * The server's permission refusals name a permission ("Your role does not permit
 * workflow:execute"); people read what it means instead.
 */
export function plainRefusal(status: number, message: string): string {
	if (status !== 403) return message;
	const m = /does not permit ([a-z_]+):([a-z_]+)/i.exec(message);
	if (!m) return message;
	const what: Record<string, string> = {
		'workflow:read': 'view workflows',
		'workflow:create': 'make workflows',
		'workflow:update': 'change workflows',
		'workflow:delete': 'delete this workflow',
		'workflow:execute': 'run workflows',
		'workflow:folder_rename': 'change spaces',
		'invocation_history:read': 'view runs',
		'invocation_history:delete': 'remove records',
		'database:read': 'view data',
		'database:create': 'create data',
		'database:update': 'change data',
		'database:delete': 'delete data',
		'trigger:read': 'view starts',
		'trigger:create': 'add starts',
		'trigger:update': 'change starts',
		'trigger:delete': 'remove starts',
		'connection:read': 'view connections',
		'connection:create': 'connect apps',
		'connection:update': 'change connections',
		'connection:delete': 'remove connections',
		'analytics:read': 'view analytics',
		'user_management:access': 'manage people or settings'
	};
	const action = what[`${m[1]}:${m[2]}`.toLowerCase()] ?? 'do that';
	return `Your role here does not let you ${action}. An owner or admin can change your role.`;
}

export interface Result<D> {
	data: D;
	cursor: T.Cursor;
}

type Query = Record<string, string | number | boolean | undefined | null>;

/** Who is calling and for which workspace (13, Part 0); set once the session is known. */
export interface RequestContext {
	base: string;
	tenant: string | null;
	strip: boolean;
	token: () => Promise<string | null>;
	/** Static headers attached to every API and live-stream request (e.g. X-Requested-With in trust_proxy mode). */
	extraHeaders?: Record<string, string>;
	/** A 503: the server is in maintenance. */
	onUnavailable?: () => void;
	/** A 401: try silent refresh; return true to retry the request once. */
	onUnauthorized?: () => Promise<boolean> | boolean;
	/** A 403/429 `LIMIT_EXCEEDED`: the request would go over one of the workspace's limits. */
	onLimit?: (refusal: T.LimitRefusal) => void;
	/** A 403 NOT_A_MEMBER: the caller was removed from the workspace while signed in. */
	onNotMember?: () => void;
	/** A 403 TENANT_NOT_READY: the workspace is still provisioning / starting up. */
	onTenantNotReady?: () => void;
}

const ctx: RequestContext = {
	base: (import.meta.env.VITE_API_BASE ?? '').replace(/\/$/, ''),
	tenant: null,
	strip: true,
	token: () => Promise.resolve(null)
};

export function configureRequests(next: Partial<RequestContext>) {
	Object.assign(ctx, next);
	if (next.base !== undefined) ctx.base = next.base.replace(/\/$/, '');
}
/** Tests in Node need an absolute origin. */
export function setApiBase(url: string) {
	ctx.base = url.replace(/\/$/, '');
}
export function apiBase() {
	return ctx.base;
}
export function requestContext(): Readonly<RequestContext> {
	return ctx;
}

/**
 * A space id the console made up because the server has no spaces (headless): the server
 * does not know it, so list queries leave it (and its cut) out instead of sending it.
 */
let placeholderSpaceId: string | null = null;
export function setPlaceholderSpace(id: string | null) {
	placeholderSpaceId = id;
}

export function url(path: string, query?: Query, noTenant = false): string {
	const q = new URLSearchParams();
	const dropScope = placeholderSpaceId !== null && query?.spaceId === placeholderSpaceId;
	for (const [k, v] of Object.entries(query ?? {})) {
		if (dropScope && (k === 'spaceId' || k === 'cut')) continue;
		if (v !== undefined && v !== null && v !== '') q.set(k, String(v));
	}
	const qs = q.toString();
	const resolved = noTenant ? path : withTenant(path, ctx.tenant, ctx.strip);
	return `${ctx.base}${resolved}${qs ? `?${qs}` : ''}`;
}

export async function authHeaders(): Promise<Record<string, string>> {
	const token = await ctx.token();
	return {
		...ctx.extraHeaders,
		...(token ? { Authorization: `Bearer ${token}` } : {})
	};
}

const NO_TENANT_PATHS = new Set(['/api/runtime/me/tenants', '/api/runtime/permissions', '/health']);

function normalizeHeaders(h?: HeadersInit): Record<string, string> {
	if (!h) return {};
	if (h instanceof Headers) return Object.fromEntries(h.entries());
	if (Array.isArray(h)) return Object.fromEntries(h);
	return { ...h };
}

async function dispatchFetch(
	targetUrl: string,
	makeInit: () => Promise<RequestInit>,
	retried = false
): Promise<Response> {
	let res: Response;
	try {
		res = await fetch(targetUrl, await makeInit());
	} catch {
		throw new ApiRequestError(0, 'network', 'Runtara cannot be reached right now.');
	}
	if (res.status === 503) {
		ctx.onUnavailable?.();
		throw new ApiRequestError(503, 'unavailable', 'Runtara is being updated.');
	}
	if (res.status === 401) {
		if (!retried && ctx.onUnauthorized && (await ctx.onUnauthorized())) {
			return dispatchFetch(targetUrl, makeInit, true);
		}
		throw new ApiRequestError(401, 'unauthorized', 'Your session has expired.');
	}
	if (res.status === 403 || res.status === 429) {
		const body = (await res
			.clone()
			.json()
			.catch(() => null)) as
			(Omit<Partial<T.LimitRefusal>, 'code'> & { error?: string; code?: string }) | null;
		if (body?.error === 'NOT_A_MEMBER') {
			ctx.onNotMember?.();
			throw new ApiRequestError(
				403,
				'NOT_A_MEMBER',
				'You are no longer a member of this workspace.'
			);
		}
		if (
			res.status === 403 &&
			(body?.code === 'TENANT_NOT_READY' || body?.error === 'TENANT_NOT_READY')
		) {
			ctx.onTenantNotReady?.();
			throw new ApiRequestError(
				403,
				'TENANT_NOT_READY',
				'This workspace is still starting up. Try again in a moment.',
				body
			);
		}
		if (body?.code === 'LIMIT_EXCEEDED') {
			const refusal = body as T.LimitRefusal;
			ctx.onLimit?.(refusal);
			throw new ApiRequestError(
				res.status,
				'LIMIT_EXCEEDED',
				refusal.limit && refusal.maximum !== undefined
					? limitNotice(refusal).text
					: (body.message ?? 'This workspace has reached one of its limits.'),
				body
			);
		}
	}
	return res;
}

async function send(
	method: string,
	path: string,
	opts: { query?: Query; body?: unknown; noTenant?: boolean }
): Promise<Response> {
	return dispatchFetch(url(path, opts.query, opts.noTenant), async () => ({
		method,
		headers: {
			...(opts.body !== undefined ? { 'Content-Type': 'application/json' } : {}),
			...(await authHeaders())
		},
		body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined
	}));
}

function cleanQuery<Q extends Record<string, unknown>>(query?: Q): Q | undefined {
	if (!query) return undefined;
	const dropScope = placeholderSpaceId !== null && query.spaceId === placeholderSpaceId;
	const out: Record<string, unknown> = {};
	let hasAny = false;
	for (const [k, v] of Object.entries(query)) {
		if (dropScope && (k === 'spaceId' || k === 'cut')) continue;
		if (v !== undefined && v !== null && v !== '') {
			out[k] = v;
			hasAny = true;
		}
	}
	return hasAny ? (out as Q) : undefined;
}

async function runtimeFetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
	const raw = typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
	const qIdx = raw.indexOf('?');
	const path = qIdx >= 0 ? raw.slice(0, qIdx) : raw;
	let qs = qIdx >= 0 ? raw.slice(qIdx) : '';
	if (qs) {
		const rawParams = new URLSearchParams(qs.slice(1));
		const dropScope =
			placeholderSpaceId !== null && rawParams.get('spaceId') === placeholderSpaceId;
		const cleaned = new URLSearchParams();
		for (const [k, v] of rawParams.entries()) {
			if (dropScope && (k === 'spaceId' || k === 'cut')) continue;
			if (v !== '') cleaned.append(k, v);
		}
		const nextQs = cleaned.toString();
		qs = nextQs ? `?${nextQs}` : '';
	}
	const resolved = NO_TENANT_PATHS.has(path) ? path : withTenant(path, ctx.tenant, ctx.strip);
	const targetUrl = `${ctx.base}${resolved}${qs}`;

	return dispatchFetch(targetUrl, async () => ({
		...init,
		headers: {
			...normalizeHeaders(init?.headers),
			...(await authHeaders())
		},
		body: init?.body ?? undefined
	}));
}

/** OpenAPI-generated Runtara Runtime API client wired to tenant prefixing, auth refresh, and error hooks. */
export const runtimeApi = new RuntimeApi({
	baseUrl: '',
	customFetch: runtimeFetch
});

type RawErrorBody = {
	error?: string;
	code?: string;
	message?: string | null;
};

async function toGeneratedError(err: unknown): Promise<ApiRequestError> {
	if (err instanceof ApiRequestError) return err;
	if (err && typeof err === 'object' && 'status' in err) {
		const res = err as HttpResponse<unknown, unknown>;
		let body: RawErrorBody | null = null;
		if (res.error && typeof res.error === 'object' && !(res.error instanceof Error)) {
			body = res.error;
		} else if (typeof res.clone === 'function' && !res.bodyUsed) {
			body = (await res
				.clone()
				.json()
				.catch(() => null)) as RawErrorBody | null;
		}
		return new ApiRequestError(
			res.status,
			body?.code ?? body?.error ?? 'unknown',
			body?.message || body?.error || 'Something went wrong.',
			body ?? undefined
		);
	}
	return new ApiRequestError(0, 'unknown', 'Something went wrong.');
}

async function callGeneratedPlain<D>(promise: Promise<HttpResponse<unknown, unknown>>): Promise<D> {
	try {
		const res = await promise;
		if (res.status === 204) return undefined as D;
		return res.data as D;
	} catch (err) {
		throw await toGeneratedError(err);
	}
}

async function callGeneratedEnvelope<D>(
	promise: Promise<HttpResponse<unknown, unknown>>
): Promise<Result<D>> {
	let res: HttpResponse<unknown, unknown>;
	try {
		res = await promise;
	} catch (err) {
		throw await toGeneratedError(err);
	}
	const cursor = res.headers.get('Live-Cursor') ?? '';
	if (res.status === 202 || res.status === 204) {
		if (res.data === null || res.data === undefined) {
			return { data: undefined as D, cursor };
		}
		if (typeof res.data === 'object' && 'data' in res.data) {
			return { data: (res.data as T.ApiOk<D>).data, cursor };
		}
		return { data: res.data as D, cursor };
	}
	if (res.data && typeof res.data === 'object' && 'success' in res.data) {
		const envelope = res.data as T.ApiOk<D> | (T.ApiError & { code?: string });
		if (envelope.success === false) {
			throw new ApiRequestError(
				res.status,
				envelope.code ?? envelope.error ?? 'unknown',
				envelope.message || envelope.error || 'Something went wrong.'
			);
		}
		return { data: envelope.data, cursor };
	}
	return { data: res.data as D, cursor };
}

const enc = (v: string) => encodeURIComponent(v);

/** A catalog query without its empty parts (an absent `q` and a null cursor are not sent). */
function catalogQuery(
	query: T.CatalogPageQuery,
	extra: Record<string, string | number> = {}
): Record<string, string | number> {
	const out: Record<string, string | number> = { ...extra };
	if (query.q?.trim()) out.q = query.q.trim();
	if (query.limit !== undefined) out.limit = query.limit;
	if (query.cursor) out.cursor = query.cursor;
	return out;
}

const RT = '/api/runtime';

export interface LibraryQuery {
	spaceId?: string;
	cut?: string;
	deep?: boolean;
	q?: string;
	flag?: string;
	sort?: string;
	page?: number;
	size?: number;
}

export const access = {
	me: () => callGeneratedPlain<T.Me>(runtimeApi.api.meHandler()),
	/** Asked without a tenant in the path. */
	myTenants: async (): Promise<T.MyTenants> => {
		try {
			const res = await runtimeApi.api.myTenantsHandler();
			return res.data;
		} catch (err) {
			if (err instanceof ApiRequestError) throw err;
			const status = err && typeof err === 'object' && 'status' in err ? Number(err.status) : 0;
			throw new ApiRequestError(status, 'unknown', 'Your workspaces could not be loaded.');
		}
	},
	/** At the server's root, without a tenant. */
	health: async (): Promise<{ status: number; body: T.Health | null }> => {
		const res = await fetch(`${ctx.base}/health`);
		return { status: res.status, body: res.ok ? ((await res.json()) as T.Health) : null };
	}
};

export const core = {
	workspace: () => callGeneratedEnvelope<T.Workspace>(runtimeApi.api.getWorkspace()),
	spaces: () => callGeneratedEnvelope<T.SpacesResponse>(runtimeApi.api.listSpaces()),
	createSpace: (req: T.CreateSpaceRequest) =>
		callGeneratedEnvelope<T.Space>(runtimeApi.api.createSpace(req)),
	createDimension: (req: T.CreateDimensionRequest) =>
		callGeneratedEnvelope<T.Dimension>(runtimeApi.api.createDimension(req)),
	templates: () =>
		callGeneratedEnvelope<T.StarterTemplatesResponse>(runtimeApi.api.listTemplatesHandler()).then(
			(r) => r.data
		),
	llmModels: (provider?: string) =>
		callGeneratedPlain<T.LlmModelsCatalogResponse>(
			runtimeApi.api.getLlmModelsHandler(provider ? { provider } : undefined)
		),
	updateWorkspace: (req: T.UpdateWorkspaceRequest) =>
		callGeneratedEnvelope<T.Workspace>(runtimeApi.api.updateWorkspace(req)),
	updateSpace: (spaceId: T.Id, req: T.UpdateSpaceRequest) =>
		callGeneratedEnvelope<T.Space>(runtimeApi.api.updateSpace(enc(spaceId), req)),
	/** Removes a space with nothing inside it; `dryRun` only counts what would move. */
	removeSpace: (spaceId: T.Id, opts?: { dryRun?: boolean }) =>
		callGeneratedEnvelope<T.SpaceRemoval>(
			runtimeApi.api.deleteSpace(enc(spaceId), opts?.dryRun ? { dryRun: true } : undefined)
		),
	rollup: (scope: T.Scope, children = false) =>
		callGeneratedEnvelope<T.RollupResponse>(
			runtimeApi.api.getSpaceRollup(enc(scope.spaceId), cleanQuery({ cut: scope.cut, children }))
		),
	groups: (spaceId: string, by: string) =>
		callGeneratedEnvelope<T.GroupsResponse>(
			runtimeApi.api.getSpaceGroups(enc(spaceId), cleanQuery({ by }))
		),
	overview: (scope: T.Scope) =>
		callGeneratedEnvelope<T.SpaceOverview>(
			runtimeApi.api.getSpaceOverview(enc(scope.spaceId), cleanQuery({ cut: scope.cut }))
		),
	spaceAiUsage: (
		spaceId: string,
		query?: { cut?: string; since?: string; until?: string; workflowId?: string }
	) =>
		callGeneratedEnvelope<T.AiUsageRollupResponse>(
			runtimeApi.api.getSpaceAiUsage(enc(spaceId), cleanQuery(query))
		).then((r) => r.data),
	workflows: (q: LibraryQuery) =>
		callGeneratedEnvelope<T.Page<T.WorkflowSummary>>(
			runtimeApi.api.listWorkflowsHandler(cleanQuery({ view: 'summary', ...q }))
		),
	/** Where a workflow lives (`spaceId`) and the other-dimension spaces it is in (`tags`). */
	placeWorkflow: (id: string, req: { spaceId?: string; tags?: string[] }) =>
		callGeneratedEnvelope<T.WorkflowSummary>(
			runtimeApi.api.updateWorkflowPlacementHandler(enc(id), req)
		).then((r) => r.data),
	connections: (q: LibraryQuery) =>
		callGeneratedEnvelope<T.Page<T.ConnectionSummary>>(
			runtimeApi.api.listConnectionsHandler(cleanQuery({ view: 'summary', ...q }))
		),
	workflowOverview: (id: string) =>
		callGeneratedEnvelope<T.WorkflowOverview>(runtimeApi.api.getWorkflowOverviewHandler(enc(id))),
	connectionOverview: (id: string) =>
		callGeneratedEnvelope<T.ConnectionOverview>(
			runtimeApi.api.getConnectionOverviewHandler(enc(id))
		),
	runs: (q: T.RunQuery & { page?: number; size?: number }) =>
		callGeneratedEnvelope<T.Page<T.RunSummary>>(
			runtimeApi.api.listAllExecutionsHandler(cleanQuery({ view: 'summary', ...q }))
		),
	runSummary: (req: T.ExecutionSummaryRequest) =>
		callGeneratedEnvelope<T.ExecutionSummary>(runtimeApi.api.executionSummaryHandler(req)),
	run: (id: string, opts?: { full?: boolean }) =>
		callGeneratedEnvelope<T.RunDetail>(
			runtimeApi.api.getExecutionMetricsHandler(enc(id), opts?.full ? { full: 'true' } : undefined)
		),
	steps: (
		workflowId: string,
		runId: string,
		opts?: {
			expandScopes?: boolean;
			scopeId?: string;
			parentScopeId?: string;
			rootScopesOnly?: boolean;
			stepIds?: string[];
			status?: string;
			sortOrder?: 'asc' | 'desc';
			limit?: number;
			offset?: number;
		}
	) =>
		callGeneratedEnvelope<T.StepsResponse>(
			runtimeApi.api.getStepSummaries(
				enc(workflowId),
				enc(runId),
				opts
					? cleanQuery({
							expandScopes: opts.expandScopes,
							scopeId: opts.scopeId,
							parentScopeId: opts.parentScopeId,
							rootScopesOnly: opts.rootScopesOnly,
							stepIds: opts.stepIds?.length ? opts.stepIds.join(',') : undefined,
							status: opts.status,
							sortOrder: opts.sortOrder,
							limit: opts.limit,
							offset: opts.offset
						})
					: undefined
			)
		),
	stepEvents: (
		workflowId: string,
		runId: string,
		query?: {
			eventType?: string;
			subtype?: string;
			scopeId?: string;
			parentScopeId?: string;
			rootScopesOnly?: boolean;
			sortOrder?: 'asc' | 'desc';
			limit?: number;
			offset?: number;
			payloadContains?: string;
			createdAfter?: string;
			createdBefore?: string;
		}
	) =>
		callGeneratedEnvelope<T.StepEventsResponse>(
			runtimeApi.api.getStepEvents(enc(workflowId), enc(runId), cleanQuery(query))
		),
	checkInstanceUpgrade: (instanceId: string, reqOrVersion?: number | T.UpgradeCheckRequest) =>
		callGeneratedEnvelope<T.UpgradeCheck>(
			runtimeApi.api.checkUpgradeHandler(
				enc(instanceId),
				typeof reqOrVersion === 'number' ? { version: reqOrVersion } : (reqOrVersion ?? {})
			)
		).then((r) => r.data),
	upgradableRuns: (
		workflowId: string,
		query?: { version?: number; after?: string; limit?: number }
	) =>
		callGeneratedEnvelope<T.UpgradableRunsPage>(
			runtimeApi.api.upgradableRunsHandler(enc(workflowId), query)
		).then((r) => r.data),
	upgradeInstance: (instanceId: string, req: T.UpgradeApplyRequest) =>
		callGeneratedEnvelope<T.UpgradeApplied>(
			runtimeApi.api.applyUpgradeHandler(enc(instanceId), req)
		).then((r) => r.data),
	listUpgradeRuns: (workflowId: string) =>
		callGeneratedEnvelope<T.UpgradeJob[]>(
			runtimeApi.api.listRunUpgradesHandler(enc(workflowId))
		).then((r) => r.data),
	startUpgradeRuns: (workflowId: string, req: T.UpgradeRunsRequest = {}) =>
		callGeneratedEnvelope<T.UpgradeJob>(
			runtimeApi.api.startRunUpgradesHandler(enc(workflowId), req)
		).then((r) => r.data),
	getUpgradeRunJob: (
		workflowId: string,
		jobId: string,
		query?: { after?: string; limit?: number; moved?: boolean }
	) =>
		callGeneratedEnvelope<T.UpgradeJobView>(
			runtimeApi.api.getRunUpgradesHandler(enc(workflowId), enc(jobId), query)
		).then((r) => r.data),
	cancelUpgradeRunJob: (workflowId: string, jobId: string) =>
		callGeneratedEnvelope<T.UpgradeJobView>(
			runtimeApi.api.cancelRunUpgradesHandler(enc(workflowId), enc(jobId))
		).then((r) => r.data),
	retry: (runId: string, fromStep: number) =>
		callGeneratedEnvelope<T.RunDetail>(
			runtimeApi.api.retryInstanceHandler(enc(runId), { fromStep })
		),
	pause: (runId: string) =>
		callGeneratedEnvelope<T.PauseResult>(runtimeApi.api.pauseInstanceHandler(enc(runId))),
	resume: (runId: string) =>
		callGeneratedEnvelope<void>(runtimeApi.api.resumeInstanceHandler(enc(runId))),
	stop: (runId: string) =>
		callGeneratedEnvelope<void>(runtimeApi.api.stopInstanceHandler(enc(runId))),
	replay: (runId: string) =>
		callGeneratedEnvelope<{ instanceId: string; status: string }>(
			runtimeApi.api.replayInstanceHandler(enc(runId))
		),
	decisions: (
		who: 'me' | 'team' | 'all',
		status: 'open' | 'all' = 'open',
		query?: T.DecisionQuery
	) =>
		callGeneratedEnvelope<T.DecisionsResponse>(
			runtimeApi.api.queryOperationRequests({
				for: who,
				status,
				question: query?.question,
				filters: query?.filters,
				sort: query?.sort
			} satisfies T.OperationsRequestsQuery as QueryOperationRequests)
		).then((r) =>
			Array.isArray(r.data?.items)
				? { ...r, data: { ...r.data, items: r.data.items.map(tidyDecision) } }
				: r
		),
	decisionQuestions: (who: 'me' | 'team' | 'all') =>
		callGeneratedEnvelope<T.DecisionQuestionsResponse>(
			runtimeApi.api.operationQueues({ for: who })
		).then((r) =>
			Array.isArray(r.data?.items)
				? { ...r, data: { ...r.data, items: r.data.items.map(tidyQuestion) } }
				: r
		),
	decision: (id: string) =>
		callGeneratedEnvelope<T.Decision>(runtimeApi.api.getOperationRequest(enc(id))).then((r) =>
			r.data && Array.isArray(r.data.facts) ? { ...r, data: tidyDecision(r.data) } : r
		),
	answer: (d: T.Decision, payload: Record<string, unknown>, note?: string) =>
		callGeneratedEnvelope<T.SubmitDecisionResponse>(
			runtimeApi.api.submitWorkflowAction(enc(d.workflowId), enc(d.runId), enc(d.id), {
				operationId: crypto.randomUUID(),
				requestId: d.requestId,
				payload,
				note: note?.trim() || undefined
			} satisfies T.SubmitDecisionRequest)
		).then((r) =>
			r.data?.decision && Array.isArray(r.data.decision.facts)
				? { ...r, data: { ...r.data, decision: tidyDecision(r.data.decision) } }
				: r
		),
	answerMany: (req: T.AnswerManyRequest) =>
		callGeneratedEnvelope<T.AnswerManyResult>(
			runtimeApi.api.submitOperationRequestsBatch(req)
		).then((r) =>
			r.data
				? {
						...r,
						data: {
							...r.data,
							answered: Array.isArray(r.data.answered)
								? r.data.answered.map((a) => (Array.isArray(a.facts) ? tidyDecision(a) : a))
								: r.data.answered,
							alreadyAnswered: Array.isArray(r.data.alreadyAnswered)
								? r.data.alreadyAnswered.map((a) => (Array.isArray(a.facts) ? tidyDecision(a) : a))
								: r.data.alreadyAnswered
						}
					}
				: r
		),
	search: (q: string) =>
		callGeneratedEnvelope<T.SearchResponse>(runtimeApi.api.searchHandler(cleanQuery({ q }))),
	issueStart: (req: T.IssueStartRequest) =>
		callGeneratedEnvelope<T.PendingStart>(runtimeApi.api.createInvocationTrigger(req)),
	pendingStart: (id: string) =>
		callGeneratedEnvelope<T.PendingStart>(runtimeApi.api.getInvocationTrigger(enc(id))),
	sendSample: (id: string) =>
		callGeneratedEnvelope<void>(runtimeApi.api.sampleInvocationTrigger(enc(id))),
	createFromStart: (id: string, req: T.CreateFromStartRequest) =>
		callGeneratedEnvelope<T.CreateFromStartResponse>(
			runtimeApi.api.createWorkflowFromTrigger(enc(id), req)
		),
	cancelStart: (id: string) =>
		callGeneratedEnvelope<void>(runtimeApi.api.deleteInvocationTrigger(enc(id))),
	/** The starts (triggers) of one workflow. */
	workflowStarts: (workflowId: string) =>
		callGeneratedEnvelope<T.InvocationTrigger[]>(runtimeApi.api.listInvocationTriggers()).then(
			(r) => ({ ...r, data: r.data.filter((t) => t.workflow_id === workflowId) })
		),
	updateStart: (id: string, req: T.UpdateInvocationTriggerRequest) =>
		callGeneratedEnvelope<T.InvocationTrigger>(
			runtimeApi.api.updateInvocationTrigger(enc(id), req)
		),
	/** A new start for an existing workflow (POST /triggers with its workflow). */
	addStart: (req: T.CreateInvocationTriggerRequest) =>
		callGeneratedEnvelope<T.InvocationTrigger>(runtimeApi.api.createInvocationTrigger(req)),
	/** A request start's new id and address; the old address stops working. */
	newStartAddress: (id: string) =>
		callGeneratedEnvelope<T.InvocationTrigger>(runtimeApi.api.replaceTriggerAddress(enc(id))),
	removeStart: (id: string) =>
		callGeneratedEnvelope<void>(runtimeApi.api.deleteInvocationTrigger(enc(id))),
	workflowVersions: (id: string) =>
		callGeneratedEnvelope<T.WorkflowVersionInfo[]>(
			runtimeApi.api.listWorkflowVersionsHandler(enc(id))
		),
	// Records (existing runtime endpoints, Spec 16).
	runStates: () => callGeneratedEnvelope<T.WorkflowState[]>(runtimeApi.api.runStateHandler()),
	queryRuns: (req: T.RunQueryRequest) =>
		callGeneratedEnvelope<T.RunQueryResult>(runtimeApi.api.runQueryHandler(req)),
	removeRecords: (req: T.RemoveRecordsRequest) =>
		callGeneratedEnvelope<T.RemoveRecordsResult>(runtimeApi.api.runRemoveHandler(req)).then(
			(r) => r.data
		),
	// DSL 4.0 Studio, Agents & REPL (plain & enveloped per runtara-server).
	agents: () => callGeneratedPlain<T.ListAgentsResponse>(runtimeApi.api.listAgentsHandler()),
	agent: (name: string) =>
		callGeneratedPlain<T.AgentInfo>(runtimeApi.api.getAgentHandler(enc(name))),
	testCapability: (agentName: string, capabilityId: string, body: T.TestAgentRequest) =>
		callGeneratedPlain<T.TestAgentResponse>(
			runtimeApi.api.testAgentHandler(enc(agentName), enc(capabilityId), body)
		),
	// The agent catalog as summaries, paged and searched; schemas only for the capabilities asked
	// for (runtara-cloud docs/agent-catalog-api.md, A1–A3). The Studio never loads all of it.
	/** A page of agent summaries (`GET /agents?q=&limit=&cursor=`), best match first. */
	agentsPage: (query: T.CatalogPageQuery = {}) =>
		callGeneratedPlain<T.AgentsPage>(
			runtimeApi.api.listAgentsHandler(catalogQuery(query, { limit: query.limit ?? 50 }))
		),
	/** A page of one agent's capability summaries; a search group's cursor continues here. */
	agentCapabilities: (agentId: string, query: T.CatalogPageQuery = {}) =>
		callGeneratedPlain<T.AgentCapabilitiesPage>(
			runtimeApi.api.listAgentCapabilitiesHandler(enc(agentId), catalogQuery(query))
		),
	/** One search across every agent, grouped by agent, a few capabilities each. */
	searchCapabilities: (query: T.CapabilitySearchQuery = {}) =>
		callGeneratedPlain<T.CapabilitySearchResponse>(
			runtimeApi.api.searchCapabilitiesHandler(
				catalogQuery(query, query.perAgent !== undefined ? { per_agent: query.perAgent } : {})
			)
		),
	/** The full schemas of the capabilities asked for (at most 100), under their agents. */
	capabilitySchemas: (capabilities: T.CapabilityRef[]) =>
		callGeneratedPlain<T.CapabilitySchemasResponse>(
			runtimeApi.api.capabilitySchemasHandler({ capabilities })
		),
	/** A workflow and one version of it: the latest, unless `versionNumber` is given. */
	workflowDetail: (id: string, versionNumber?: number) =>
		callGeneratedEnvelope<T.WorkflowDetail>(
			runtimeApi.api.getWorkflowHandler(
				enc(id),
				versionNumber !== undefined ? { versionNumber } : undefined
			)
		).then((r) => r.data),
	createWorkflow: (body: T.CreateWorkflowRequest) =>
		callGeneratedEnvelope<T.WorkflowDetail>(
			runtimeApi.api.createWorkflowHandler({
				...body,
				description: body.description ?? ''
			})
		).then((r) => r.data),
	updateWorkflow: (id: string, body: T.UpdateWorkflowPayload) =>
		callGeneratedPlain<T.UpdateWorkflowResult>(
			runtimeApi.api.updateWorkflowHandler(enc(id), body as UpdateWorkflowRequest)
		),
	updateWorkflowSlug: (id: string, slug: string) =>
		callGeneratedEnvelope<{ slug: string }>(
			runtimeApi.api.updateWorkflowSlugHandler(enc(id), { slug })
		).then((r) => r.data),
	publishWorkflowAgent: (id: string) =>
		callGeneratedEnvelope<T.PublishWorkflowAgentResult>(
			runtimeApi.api.publishWorkflowAgentHandler(enc(id))
		).then((r) => r.data),
	unpublishWorkflowAgent: (id: string) =>
		callGeneratedEnvelope<{ slug: string }>(
			runtimeApi.api.unpublishWorkflowAgentHandler(enc(id))
		).then((r) => r.data),
	/** A version's Lisp source with its checksum (the latest when `version` is absent). */
	workflowSource: (id: string, opts?: { version?: number; includeSidecar?: boolean }) =>
		callGeneratedEnvelope<T.WorkflowSource>(
			runtimeApi.api.readWorkflowSourceHandler(
				enc(id),
				cleanQuery({
					version: opts?.version,
					includeSidecar: opts?.includeSidecar
				})
			)
		).then((r) => r.data),
	/**
	 * Save a workflow's source against the version and checksum it was read at (`base`).
	 * A newer write in between fails with 409 `source_conflict`; see `sourceConflictOf`.
	 */
	saveWorkflowSource: (id: string, body: T.SaveSourceRequest) =>
		callGeneratedEnvelope<T.SaveSourceResult>(
			runtimeApi.api.saveWorkflowSourceHandler(enc(id), body)
		).then((r) => r.data),
	deleteWorkflow: (id: string) =>
		callGeneratedPlain<void>(runtimeApi.api.deleteWorkflowHandler(enc(id))),
	cloneWorkflow: (id: string, req: { name: string; spaceId?: string | null }) =>
		callGeneratedPlain<{
			workflowId: string;
			newWorkflowId: string;
			slug?: string;
			spaceId?: string | null;
		}>(runtimeApi.api.cloneWorkflowHandler(enc(id), req)),
	compilationProgress: (id: string, version: number | string) =>
		callGeneratedPlain<T.CompilationProgressResponse>(
			runtimeApi.api.compilationProgressHandler(enc(id), Number(version))
		),
	compileWorkflow: (id: string, version: string | number, opts?: { forceRecompile?: boolean }) =>
		callGeneratedPlain<T.CompileWorkflowResult>(
			runtimeApi.api.compileWorkflowHandler(
				enc(id),
				enc(String(version)),
				opts?.forceRecompile ? { forceRecompile: true } : undefined
			)
		),
	/**
	 * Make `version` the live (current) one new runs get. Saves after it write a new version
	 * (the draft) instead of changing the live one; runs already going keep theirs.
	 */
	setCurrentVersion: (id: string, version: number) =>
		callGeneratedPlain<unknown>(runtimeApi.api.setCurrentVersionHandler(enc(id), version)),
	/** Start a run; `version` pins the version to run (the server's default is the current one). */
	executeWorkflow: (id: string, body: T.ExecuteWorkflowPayload, version?: number) =>
		callGeneratedEnvelope<T.ExecuteWorkflowResult>(
			runtimeApi.api.executeWorkflowHandler(
				enc(id),
				body,
				version !== undefined ? { version } : undefined
			)
		).then((r) => r.data),
	replEval: (body: T.ReplEvalRequest) =>
		callGeneratedPlain<T.ReplEvalResponse>(runtimeApi.api.evalReplHandler(body)),
	// Dry runs (with optional in-memory blobFixtures)
	dryRunPrepare: (body: T.DryRunPrepareRequest) =>
		callGeneratedEnvelope<T.DryRunPrepareResponse>(runtimeApi.api.dryRunPrepareHandler(body)).then(
			(r) => r.data
		),
	dryRunWorkflow: (body: T.DryRunRequest) =>
		callGeneratedEnvelope<T.DryRunResponse>(runtimeApi.api.dryRunHandler(body)).then((r) => r.data),
	// BlobRef direct upload, metadata, safe preview URLs, and workspace BYO blob storage
	initBlobUpload: (body: T.BlobUploadInitRequest) =>
		callGeneratedPlain<T.BlobUploadInitResponse>(runtimeApi.api.initBlobUploadHandler(body)),
	uploadBlobContent: async (
		init: Pick<T.BlobUploadInitResponse, 'blobId' | 'uploadMode' | 'uploadUrl'>,
		file: Blob,
		contentType: string
	): Promise<void> => {
		if (!init.uploadUrl) {
			throw new ApiRequestError(
				400,
				'BLOB_INVALID_STATE',
				'Blob upload URL is missing for an already-ready or invalid upload initialization.'
			);
		}
		const isPresigned = init.uploadMode === 'presigned_put' && /^https?:\/\//i.test(init.uploadUrl);
		const res = isPresigned
			? await fetch(init.uploadUrl, {
					method: 'PUT',
					headers: { 'Content-Type': contentType || 'application/octet-stream' },
					body: file
				})
			: await dispatchFetch(url(init.uploadUrl), async () => ({
					method: 'PUT',
					headers: {
						'Content-Type': contentType || 'application/octet-stream',
						...(await authHeaders())
					},
					body: file
				}));
		if (!res.ok) {
			const body = (await res.json().catch(() => null)) as {
				error?: string;
				message?: string;
			} | null;
			throw new ApiRequestError(
				res.status,
				body?.error ?? 'BLOB_UPLOAD_FAILED',
				body?.message ?? `File upload failed (${res.status}).`
			);
		}
	},
	commitBlobUpload: (blobId: string) =>
		callGeneratedPlain<T.BlobRef>(runtimeApi.api.commitBlobUploadHandler(enc(blobId))),
	uploadBlob: async (file: File, opts?: { idempotencyKey?: string }): Promise<T.BlobRef> => {
		const contentType = file.type || 'application/octet-stream';
		const init = await core.initBlobUpload({
			filename: file.name || null,
			contentType,
			sizeBytes: file.size,
			idempotencyKey: opts?.idempotencyKey ?? null
		});
		if (init.maxBytes > 0 && file.size > init.maxBytes) {
			throw new ApiRequestError(
				413,
				'BLOB_QUOTA_EXCEEDED',
				`File exceeds the maximum allowed size (${init.maxBytes} bytes).`
			);
		}
		if (init.alreadyReady || init.uploadMode === 'already_ready' || !init.uploadUrl) {
			return init.blobRef ?? (await core.commitBlobUpload(init.blobId));
		}
		await core.uploadBlobContent(init, file, contentType);
		return core.commitBlobUpload(init.blobId);
	},
	getBlobMeta: (blobId: string) =>
		callGeneratedPlain<T.BlobRef>(runtimeApi.api.getBlobMetaHandler(enc(blobId))),
	getBlobPreviewUrl: (blobId: string) =>
		callGeneratedPlain<T.BlobPreviewUrlResponse>(
			runtimeApi.api.getBlobPreviewUrlHandler(enc(blobId))
		),
	getTenantBlobConfig: () =>
		callGeneratedPlain<T.TenantBlobConfig>(runtimeApi.api.getTenantBlobConfigHandler()),
	putTenantBlobConfig: (body: T.TenantBlobConfig) =>
		callGeneratedPlain<T.TenantBlobConfig>(runtimeApi.api.putTenantBlobConfigHandler(body)),
	// Connecting an app: the existing connection endpoints (plain JSON).
	connectionTypes: () =>
		callGeneratedPlain<T.ConnectionTypesResponse>(runtimeApi.api.listConnectionTypesHandler()),
	connectionOffer: (req: T.CreateConnectionRequest) =>
		callGeneratedPlain<T.ConnectionOfferResponse>(runtimeApi.api.offerForCreateHandler(req)),
	/** Engine-side SSRF-guarded SSH host-key scan for SFTP connection setup. */
	sshKeyscan: (body: T.SshKeyscanRequest) =>
		callGeneratedPlain<T.SshKeyscanResponse>(runtimeApi.api.sshKeyscanHandler(body)),
	/** Removes the connection; workflows that use it fail at those steps until they get another. */
	removeConnection: (id: string) =>
		callGeneratedPlain<void>(runtimeApi.api.deleteConnectionHandler(enc(id))),
	createConnection: (req: T.CreateConnectionRequest) =>
		callGeneratedPlain<T.CreateConnectionResponse>(runtimeApi.api.createConnectionHandler(req)),
	/**
	 * Starts signing in to a connection's app: where to send the person. Sent with credentials:
	 * the answer sets a cookie, for this flow alone, that binds it to this browser and must come
	 * back with the app's redirect to the API's host, wherever the console is served from.
	 */
	oauthAuthorize: (id: string) =>
		callGeneratedPlain<T.OAuthAuthorizeResponse>(
			runtimeApi.api.authorizeHandler(enc(id), { credentials: 'include' })
		).catch((err) => {
			if (err instanceof ApiRequestError && err.message === 'Something went wrong.') {
				throw new ApiRequestError(err.status, err.code, 'Signing in could not start.', err.body);
			}
			throw err;
		}),
	/** A sign-in that finished without the console and waits for a member to confirm it. */
	oauthPending: (id: string) =>
		callGeneratedPlain<{ pending?: T.PendingConfirmation | null }>(
			runtimeApi.api.pendingHandler(enc(id))
		).then((r) => r.pending ?? null),
	/** Confirms (the connection becomes usable) or rejects the pending sign-in `pendingId`. */
	oauthDecide: (id: string, pendingId: string, decision: 'confirm' | 'reject') =>
		callGeneratedPlain<void>(
			decision === 'confirm'
				? runtimeApi.api.confirmHandler(enc(id), { pendingId })
				: runtimeApi.api.rejectHandler(enc(id), { pendingId })
		),
	/** Tests a saved connection with one cheap request; its status follows the answer. */
	testConnection: (id: string) =>
		callGeneratedPlain<{ data: T.ConnectionTestResult }>(
			runtimeApi.api.testConnectionHandler(enc(id))
		).then((r) => r.data),
	/** Tests a connection before it is saved: the request `createConnection` would send. */
	testUnsavedConnection: (req: T.CreateConnectionRequest) =>
		callGeneratedPlain<{ data: T.ConnectionTestResult }>(
			runtimeApi.api.testUnsavedConnectionHandler(req)
		).then((r) => r.data),
	/** One connection with its edit projection: values, which secrets are set, and its version. */
	connection: (id: string) =>
		callGeneratedPlain<T.ConnectionDetailResponse>(runtimeApi.api.getConnectionHandler(enc(id))),
	/** What to seal the secrets an update enters under. Send the same request to updateConnection. */
	connectionUpdateOffer: (id: string, req: T.UpdateConnectionRequest) =>
		callGeneratedPlain<T.ConnectionOfferResponse>(
			runtimeApi.api.offerForUpdateHandler(enc(id), req)
		),
	/** Changes a connection in place: its id, and every workflow bound to it, stay the same. */
	updateConnection: (id: string, req: T.UpdateConnectionRequest) =>
		callGeneratedPlain<T.ConnectionDetailResponse>(
			runtimeApi.api.updateConnectionHandler(enc(id), req)
		)
};

/** The stored source a save collided with, when `err` is a 409 source_conflict. */
export function sourceConflictOf(err: unknown): T.SourceConflict | null {
	if (!(err instanceof ApiRequestError) || err.code !== 'source_conflict') return null;
	const current = (err.body as { current?: T.SourceConflict } | undefined)?.current;
	return current && typeof current.source === 'string' ? current : null;
}

export const onboarding = {
	setup: () => callGeneratedEnvelope<T.SetupState>(runtimeApi.api.getSetup()),
	patchSetup: (patch: T.SetupPatch) =>
		callGeneratedEnvelope<T.SetupState>(runtimeApi.api.patchSetup(patch)),
	finishSetup: () => callGeneratedEnvelope<T.SetupState>(runtimeApi.api.finishSetup()),
	skipSetup: () => callGeneratedEnvelope<T.SetupState>(runtimeApi.api.skipSetup()),
	suggestion: (s: T.Structure) =>
		callGeneratedEnvelope<T.OrganisationSuggestion>(
			runtimeApi.api.getOrganisationSuggestion(enc(s))
		),
	createOrganisation: (req: T.CreateOrganisationRequest) =>
		callGeneratedEnvelope<T.CreateOrganisationResponse>(runtimeApi.api.createOrganisation(req)),
	aiTool: () => callGeneratedEnvelope<T.AiToolState>(runtimeApi.api.getAiTool()),
	setAiTool: (tool: T.AiTool) =>
		callGeneratedEnvelope<T.AiToolState>(runtimeApi.api.putAiTool({ tool })),
	gettingStarted: () => callGeneratedEnvelope<T.GettingStarted>(runtimeApi.api.getGettingStarted()),
	dismissGettingStarted: () =>
		callGeneratedEnvelope<T.GettingStarted>(runtimeApi.api.dismissGettingStarted()),
	suggestions: () => callGeneratedEnvelope<T.SuggestionsResponse>(runtimeApi.api.getSuggestions())
};

export const live = {
	streamUrl: (clientId: string, lastEventId: string | null) =>
		url('/api/live/stream', { clientId, lastEventId }),
	setTopics: (clientId: string, topics: string[]): Promise<Result<T.TopicsResponse>> =>
		callGeneratedEnvelope<T.TopicsResponse>(
			runtimeApi.api.putClientTopics(enc(clientId), { topics })
		).then((r) => ({ data: r.data, cursor: r.cursor || r.data.cursor }))
};

/** Settings: API keys (/api/runtime/api-keys), people, roles and invitations (/api/runtime/people/*). */
export const management = {
	apiKeys: () => callGeneratedPlain<T.ApiKey[]>(runtimeApi.api.listApiKeys()),
	createApiKey: (req: string | T.CreateApiKeyInput) => {
		const body = typeof req === 'string' ? { name: req } : req;
		return callGeneratedPlain<T.CreateApiKeyResponse>(
			runtimeApi.api.createApiKey(body as CreateApiKeyRequest)
		);
	},
	revokeApiKey: (id: string) => callGeneratedPlain<void>(runtimeApi.api.revokeApiKey(enc(id))),
	revokeUserKeys: (userId: string) =>
		callGeneratedPlain<{ revoked: number }>(runtimeApi.api.revokeUserKeys(enc(userId))),
	permissions: () =>
		callGeneratedPlain<T.PermissionsMatrixResponse>(runtimeApi.api.permissionsHandler()),
	people: () => callGeneratedPlain<T.People>(runtimeApi.api.getPeople()),
	invite: (req: T.InviteRequest) =>
		callGeneratedPlain<T.InviteResponse>(runtimeApi.api.createInvitations(req)),
	renewInvitation: (id: string) =>
		callGeneratedPlain<T.Invitation>(runtimeApi.api.renewInvitation(enc(id))),
	revokeInvitation: (id: string) =>
		callGeneratedPlain<void>(runtimeApi.api.deleteInvitation(enc(id))),
	setRole: (userId: string, role: T.MemberRole) =>
		callGeneratedPlain<void>(runtimeApi.api.setMemberRole(enc(userId), { role })),
	removeMember: (userId: string) =>
		callGeneratedPlain<void>(runtimeApi.api.removeMember(enc(userId))),
	/** Leave the workspace (any member but the last owner). */
	leave: () => callGeneratedPlain<void>(runtimeApi.api.leaveWorkspace()),
	workspaceLimits: () =>
		callGeneratedEnvelope<T.WorkspaceLimitsResponse>(runtimeApi.api.getWorkspaceLimits()).then(
			(r) => r.data
		),
	platformOAuthApps: () =>
		callGeneratedEnvelope<T.PlatformOAuthAppsResponse>(runtimeApi.api.getPlatformOauthApps()).then(
			(r) => r.data
		),
	myPreferences: () =>
		callGeneratedEnvelope<T.UserPreferences>(runtimeApi.api.getUserPreferences()).then(
			(r) => r.data
		),
	updateMyPreferences: (patch: T.UpdateUserPreferencesRequest) =>
		callGeneratedEnvelope<T.UserPreferences>(runtimeApi.api.updateUserPreferences(patch)).then(
			(r) => r.data
		),
	/** In the workspace the invitation is to, which the caller is not a member of yet. */
	acceptInvitation: async (tenant: string, token: string) => {
		const res = await send('POST', withTenant(`${RT}/invitations/accept`, tenant, ctx.strip), {
			body: { token },
			noTenant: true
		});
		const body = (await res.json().catch(() => null)) as
			(T.AcceptedInvitation & { code?: string; message?: string }) | null;
		if (!res.ok)
			throw new ApiRequestError(
				res.status,
				body?.code ?? 'unknown',
				body?.message || 'The invitation could not be accepted.'
			);
		return body as T.AcceptedInvitation;
	}
};
