import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
	ApiRequestError,
	access,
	configureRequests,
	core,
	live,
	management,
	runtimeApi,
	setApiBase,
	setPlaceholderSpace,
	url
} from './client';
import type { BlobRef, Decision, Permission } from './types';

describe('API client security and contracts', () => {
	beforeEach(() => {
		setApiBase('https://api.example.com');
		configureRequests({
			tenant: 'org_acme',
			strip: false,
			token: () => Promise.resolve('tok_initial'),
			onUnauthorized: undefined,
			onUnavailable: undefined,
			onLimit: undefined
		});
	});

	afterEach(() => {
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it('encodes interpolated path parameters and skips tenant prefix when noTenant is true', () => {
		expect(url('/api/runtime/spaces/a/b?x', undefined, false)).toBe(
			'https://api.example.com/api/runtime/org_acme/spaces/a/b?x'
		);
		expect(url('/api/runtime/me/tenants', undefined, true)).toBe(
			'https://api.example.com/api/runtime/me/tenants'
		);
	});

	it('routes access.myTenants through send() without tenant prefix and handles 503', async () => {
		const onUnavailable = vi.fn();
		configureRequests({ onUnavailable });
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ tenants: [{ id: 'org_acme', role: 'owner' }] }), {
					status: 200
				})
			)
			.mockResolvedValueOnce(new Response('unavailable', { status: 503 }));
		vi.stubGlobal('fetch', fetchMock);

		const res = await access.myTenants();
		expect(res.tenants).toEqual([{ id: 'org_acme', role: 'owner' }]);
		expect(fetchMock.mock.calls[0][0]).toBe('https://api.example.com/api/runtime/me/tenants');

		await expect(access.myTenants()).rejects.toMatchObject({ status: 503, code: 'unavailable' });
		expect(onUnavailable).toHaveBeenCalledTimes(1);
	});

	it('retries once on 401 when onUnauthorized succeeds, and throws 401 when it fails', async () => {
		let currentToken = 'expired';
		const onUnauthorized = vi.fn(() => {
			currentToken = 'fresh';
			return Promise.resolve(true);
		});
		configureRequests({
			token: () => Promise.resolve(currentToken),
			onUnauthorized
		});
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(new Response('unauthorized', { status: 401 }))
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ success: true, data: { spaces: [], dimensions: [] } }), {
					status: 200
				})
			);
		vi.stubGlobal('fetch', fetchMock);

		const r = await core.spaces();
		expect(r.data).toEqual({ spaces: [], dimensions: [] });
		expect(onUnauthorized).toHaveBeenCalledTimes(1);
		expect(fetchMock).toHaveBeenCalledTimes(2);
		expect((fetchMock.mock.calls[1][1] as RequestInit).headers).toMatchObject({
			Authorization: 'Bearer fresh'
		});

		const failAuth = vi.fn(() => Promise.resolve(false));
		configureRequests({ onUnauthorized: failAuth });
		fetchMock.mockResolvedValueOnce(new Response('unauthorized', { status: 401 }));
		await expect(core.spaces()).rejects.toThrow(ApiRequestError);
	});

	it('encodes path parameters like spaceId, id, and clientId', async () => {
		const fetchMock = vi.fn((...args: [string | URL | Request, RequestInit?]) => {
			void args;
			return Promise.resolve(
				new Response(JSON.stringify({ success: true, data: { topics: ['a'], cursor: '0001' } }), {
					status: 200
				})
			);
		});
		vi.stubGlobal('fetch', fetchMock);

		await live.setTopics('cid/1?x', ['a']);
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/live/org_acme/clients/cid%2F1%3Fx/topics'
		);

		fetchMock.mockResolvedValueOnce(
			new Response(JSON.stringify({ topics: ['b'], cursor: '0002' }), { status: 200 })
		);
		const plainRes = await live.setTopics('cid2', ['b']);
		expect(plainRes.data).toEqual({ topics: ['b'], cursor: '0002' });
		expect(plainRes.cursor).toBe('0002');
	});

	it('core.decisions posts to /api/runtime/operations/requests/query with structured body', async () => {
		const fetchMock = vi.fn((...args: [string | URL | Request, RequestInit?]) => {
			void args;
			return Promise.resolve(
				new Response(
					JSON.stringify({ success: true, data: { items: [], counts: { me: 0, team: 0 } } }),
					{ status: 200 }
				)
			);
		});
		vi.stubGlobal('fetch', fetchMock);

		await core.decisions('me', 'open', {
			question: 'wf_1/q',
			sort: 'asked',
			filters: {
				'f.Amount.min': 100
			}
		});

		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/operations/requests/query'
		);
		const init = fetchMock.mock.calls[0][1] as RequestInit;
		expect(init.method).toBe('POST');
		expect(JSON.parse(init.body as string)).toEqual({
			for: 'me',
			status: 'open',
			question: 'wf_1/q',
			filters: { 'f.Amount.min': 100 },
			sort: 'asked'
		});
	});

	it('maps network rejection to ApiRequestError(0, "network")', async () => {
		vi.stubGlobal('fetch', vi.fn().mockRejectedValueOnce(new TypeError('Failed to fetch')));
		await expect(core.spaces()).rejects.toMatchObject({
			status: 0,
			code: 'network',
			message: 'Runtara cannot be reached right now.'
		});
	});

	it('invokes onLimit for 403/429 LIMIT_EXCEEDED and puts the limit in words; ignores plain 403', async () => {
		const onLimit = vi.fn();
		configureRequests({ onLimit });
		const count = {
			error: 'Limit exceeded',
			code: 'LIMIT_EXCEEDED',
			message: 'This tenant has reached its maxWorkflows limit (5).',
			limit: 'maxWorkflows',
			maximum: 5
		};
		const rate = {
			error: 'Limit exceeded',
			code: 'LIMIT_EXCEEDED',
			message: 'This tenant has reached its apiRequestsPerMinute limit (600).',
			limit: 'apiRequestsPerMinute',
			maximum: 600,
			retryAfterSeconds: 12
		};
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(new Response(JSON.stringify(count), { status: 403 }))
			.mockResolvedValueOnce(
				new Response(JSON.stringify(rate), { status: 429, headers: { 'Retry-After': '12' } })
			)
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ success: false, error: 'forbidden', message: 'Denied' }), {
					status: 403
				})
			);
		vi.stubGlobal('fetch', fetchMock);

		await expect(core.spaces()).rejects.toMatchObject({
			status: 403,
			code: 'LIMIT_EXCEEDED',
			message: 'This workspace has reached its limit of 5 workflows.',
			body: count
		});
		expect(onLimit).toHaveBeenCalledTimes(1);
		expect(onLimit).toHaveBeenCalledWith(count);

		await expect(core.spaces()).rejects.toMatchObject({
			status: 429,
			code: 'LIMIT_EXCEEDED',
			message: 'This workspace may make at most 600 API requests a minute. Try again in 12 s.'
		});
		expect(onLimit).toHaveBeenCalledTimes(2);
		expect(onLimit).toHaveBeenLastCalledWith(rate);

		await expect(core.spaces()).rejects.toMatchObject({
			status: 403,
			code: 'forbidden',
			message: 'Denied'
		});
		expect(onLimit).toHaveBeenCalledTimes(2);
	});

	it('recognises a caller removed from the workspace (403 NOT_A_MEMBER) and says so', async () => {
		const onNotMember = vi.fn();
		configureRequests({ onNotMember });
		vi.stubGlobal(
			'fetch',
			vi
				.fn()
				.mockResolvedValue(
					new Response(
						JSON.stringify({ error: 'NOT_A_MEMBER', message: 'Not a member of this tenant' }),
						{ status: 403 }
					)
				)
		);
		await expect(core.spaces()).rejects.toMatchObject({
			status: 403,
			code: 'NOT_A_MEMBER',
			message: 'You are no longer a member of this workspace.'
		});
		expect(onNotMember).toHaveBeenCalledTimes(1);
		configureRequests({ onNotMember: undefined });
	});

	it('handles 202/204 empty and JSON bodies and extracts Live-Cursor', async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(null, { status: 204, headers: { 'Live-Cursor': '000000000099' } })
			)
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ success: true, data: { paused: true } }), {
					status: 202,
					headers: { 'Live-Cursor': '000000000100' }
				})
			)
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ success: true, data: { spaces: [], dimensions: [] } }), {
					status: 200
				})
			);
		vi.stubGlobal('fetch', fetchMock);

		const r204 = await core.sendSample('tr_1');
		expect(r204).toEqual({ data: undefined, cursor: '000000000099' });

		const r202 = await core.pause('run_1');
		expect(r202).toEqual({ data: { paused: true }, cursor: '000000000100' });

		const r200 = await core.spaces();
		expect(r200.cursor).toBe('');
	});

	it('handles plain() and getPlain() for management.*, connection*, and access.me', async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(new Response(null, { status: 204 }))
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ error: 'invalid_name', message: 'Bad key name' }), {
					status: 422
				})
			)
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ error: 'missing_field', message: 'API key is needed.' }), {
					status: 422
				})
			)
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ org_id: 'org_acme', role: 'owner', permissions: {} }), {
					status: 200
				})
			)
			.mockResolvedValueOnce(new Response('oops', { status: 500 }));
		vi.stubGlobal('fetch', fetchMock);

		expect(await management.revokeApiKey('key/1')).toBeUndefined();
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/api-keys/key%2F1'
		);
		expect((fetchMock.mock.calls[0][1] as RequestInit).method).toBe('DELETE');

		await expect(management.createApiKey('CI')).rejects.toMatchObject({
			status: 422,
			code: 'invalid_name',
			message: 'Bad key name'
		});
		expect(fetchMock.mock.calls[1][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/api-keys'
		);

		await expect(
			core.connectionOffer({
				title: 'Stripe',
				integrationId: 'stripe',
				connectionParameters: {}
			})
		).rejects.toMatchObject({
			status: 422,
			code: 'missing_field',
			message: 'API key is needed.'
		});
		expect(fetchMock.mock.calls[2][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/connections/offer'
		);

		const me = await access.me();
		expect(me).toMatchObject({ org_id: 'org_acme', role: 'owner' });
		expect(fetchMock.mock.calls[3][0]).toBe('https://api.example.com/api/runtime/org_acme/me');

		await expect(access.me()).rejects.toMatchObject({
			status: 500,
			code: 'unknown',
			message: 'Something went wrong.'
		});
	});

	it('core.answer sends a fresh UUID operationId and trims optional note', async () => {
		const fetchMock = vi.fn((...args: [string | URL | Request, RequestInit?]) => {
			void args;
			return Promise.resolve(
				new Response(JSON.stringify({ success: true, data: { status: 'accepted' } }), {
					status: 200
				})
			);
		});
		vi.stubGlobal('fetch', fetchMock);

		const decision = {
			id: 'act/1',
			requestId: 'req_1',
			runId: 'run/1',
			workflowId: 'wf/1'
		} as Decision;

		await core.answer(decision, { decision: 'approve' }, '  looks good  ');
		await core.answer(decision, { decision: 'reject' }, '   ');

		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1/instances/run%2F1/actions/act%2F1/submit'
		);
		const body1 = JSON.parse((fetchMock.mock.calls[0][1] as RequestInit).body as string) as Record<
			string,
			unknown
		>;
		const body2 = JSON.parse((fetchMock.mock.calls[1][1] as RequestInit).body as string) as Record<
			string,
			unknown
		>;

		expect(body1.operationId).toMatch(
			/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
		);
		expect(body2.operationId).toMatch(
			/^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i
		);
		expect(body1.operationId).not.toBe(body2.operationId);
		expect(body1).toMatchObject({
			requestId: 'req_1',
			payload: { decision: 'approve' },
			note: 'looks good'
		});
		expect('note' in body2).toBe(false);
	});

	it('enforces method, encoded URL, and body contracts for Spec 11/14/15 endpoints and source editing', async () => {
		const fetchMock = vi.fn(() =>
			Promise.resolve(
				new Response(JSON.stringify({ success: true, data: {} }), {
					status: 200
				})
			)
		);
		vi.stubGlobal('fetch', fetchMock);

		await core.updateWorkspace({ name: 'Acme', description: 'Widgets' });
		await core.answerMany({
			operationId: 'op_1',
			answers: [{ decisionId: 'd1', value: 'yes' }],
			note: 'batch'
		});
		await core.workflowSource('wf/1', { includeSidecar: true });
		await core.saveWorkflowSource('wf/1', {
			source: '(ns x)',
			base: { version: 2, checksum: 'abc' }
		});

		const calls = fetchMock.mock.calls.map((c) => {
			const init = (c as unknown[])[1] as RequestInit;
			return {
				url: (c as unknown[])[0] as string,
				method: init.method,
				body: init.body ? (JSON.parse(init.body as string) as unknown) : undefined
			};
		});

		expect(calls).toEqual([
			{
				method: 'PATCH',
				url: 'https://api.example.com/api/runtime/org_acme/workspace',
				body: { name: 'Acme', description: 'Widgets' }
			},
			{
				method: 'POST',
				url: 'https://api.example.com/api/runtime/org_acme/operations/requests/submit-batch',
				body: {
					operationId: 'op_1',
					answers: [{ decisionId: 'd1', value: 'yes' }],
					note: 'batch'
				}
			},
			{
				method: 'GET',
				url: 'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1/source?includeSidecar=true',
				body: undefined
			},
			{
				method: 'PUT',
				url: 'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1/source',
				body: { source: '(ns x)', base: { version: 2, checksum: 'abc' } }
			}
		]);
	});

	it('reads server error envelopes using code and falls back to error when message is omitted or null', async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: false,
						code: 'INPUT_ALREADY_ANSWERED',
						error: 'Conflict'
					}),
					{ status: 409 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: false,
						error: 'Request timed out'
					}),
					{ status: 504 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						code: 'INVITATION_EXISTS',
						error: 'Already invited',
						message: null
					}),
					{ status: 409 }
				)
			);
		vi.stubGlobal('fetch', fetchMock);

		await expect(core.decision('req_1')).rejects.toMatchObject({
			status: 409,
			code: 'INPUT_ALREADY_ANSWERED',
			message: 'Conflict'
		});

		await expect(core.decision('req_2')).rejects.toMatchObject({
			status: 504,
			code: 'Request timed out',
			message: 'Request timed out'
		});

		await expect(
			management.invite({ emails: ['ada@acme.test'], role: 'member' })
		).rejects.toMatchObject({
			status: 409,
			code: 'INVITATION_EXISTS',
			message: 'Already invited'
		});
	});

	it('uses aligned /api/runtime paths for people, operations, triggers, and run records', async () => {
		const fetchMock = vi.fn(() =>
			Promise.resolve(
				new Response(JSON.stringify({ success: true, data: {} }), {
					status: 200
				})
			)
		);
		vi.stubGlobal('fetch', fetchMock);

		await management.people();
		await management.invite({ emails: ['ada@acme.test'], role: 'admin' });
		await management.revokeInvitation('inv/1');
		await core.decisionQuestions('team');
		await core.decision('req/1');
		await core.issueStart({ source: 'request', name: 'Orders', spaceId: 'sp_1' });
		await core.pendingStart('trig/1');
		await core.sendSample('trig/1');
		await core.createFromStart('trig/1', { name: 'Handle order', open: true });
		await core.cancelStart('trig/1');
		await core.runStates();
		await core.queryRuns({
			workflow: 'wf_1',
			query: { limit: 20, offset: 0, latestPerLabel: true }
		});

		const calls = fetchMock.mock.calls.map((c) => {
			const init = (c as unknown[])[1] as RequestInit;
			return {
				url: (c as unknown[])[0] as string,
				method: init.method ?? 'GET',
				body: init.body ? (JSON.parse(init.body as string) as unknown) : undefined
			};
		});

		expect(calls).toEqual([
			{
				method: 'GET',
				url: 'https://api.example.com/api/runtime/org_acme/people',
				body: undefined
			},
			{
				method: 'POST',
				url: 'https://api.example.com/api/runtime/org_acme/people/invitations',
				body: { emails: ['ada@acme.test'], role: 'admin' }
			},
			{
				method: 'DELETE',
				url: 'https://api.example.com/api/runtime/org_acme/people/invitations/inv%2F1',
				body: undefined
			},
			{
				method: 'GET',
				url: 'https://api.example.com/api/runtime/org_acme/operations/queues?for=team',
				body: undefined
			},
			{
				method: 'GET',
				url: 'https://api.example.com/api/runtime/org_acme/operations/requests/req%2F1',
				body: undefined
			},
			{
				method: 'POST',
				url: 'https://api.example.com/api/runtime/org_acme/triggers',
				body: { source: 'request', name: 'Orders', spaceId: 'sp_1' }
			},
			{
				method: 'GET',
				url: 'https://api.example.com/api/runtime/org_acme/triggers/trig%2F1',
				body: undefined
			},
			{
				method: 'POST',
				url: 'https://api.example.com/api/runtime/org_acme/triggers/trig%2F1/sample',
				body: undefined
			},
			{
				method: 'POST',
				url: 'https://api.example.com/api/runtime/org_acme/triggers/trig%2F1/workflow',
				body: { name: 'Handle order', open: true }
			},
			{
				method: 'DELETE',
				url: 'https://api.example.com/api/runtime/org_acme/triggers/trig%2F1',
				body: undefined
			},
			{
				method: 'GET',
				url: 'https://api.example.com/api/runtime/org_acme/runs/state',
				body: undefined
			},
			{
				method: 'POST',
				url: 'https://api.example.com/api/runtime/org_acme/runs/query',
				body: {
					workflow: 'wf_1',
					query: { limit: 20, offset: 0, latestPerLabel: true }
				}
			}
		]);
	});

	it('routes OpenAPI-generated runtimeApi calls through tenant prefixing, 401 retry, 403 limit refusals, and 204 handling', async () => {
		let tok = 'expired';
		const onUnauthorized = vi.fn(() => {
			tok = 'refreshed';
			return true;
		});
		const onLimit = vi.fn();
		configureRequests({
			token: () => Promise.resolve(tok),
			onUnauthorized,
			onLimit
		});

		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(new Response('unauthorized', { status: 401 }))
			.mockResolvedValueOnce(
				new Response(JSON.stringify([{ id: 'key_1', name: 'CI' }]), { status: 200 })
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						error: 'Limit exceeded',
						code: 'LIMIT_EXCEEDED',
						message: 'This tenant has reached its maxApiKeys limit (3).',
						limit: 'maxApiKeys',
						maximum: 3
					}),
					{ status: 403 }
				)
			)
			.mockResolvedValueOnce(
				new Response(null, { status: 204, headers: { 'Live-Cursor': '000000000777' } })
			)
			.mockResolvedValueOnce(
				new Response(JSON.stringify([{ workflowId: 'wf_1', stateSchema: {} }]), {
					status: 200,
					headers: { 'Live-Cursor': '000000000778' }
				})
			);
		vi.stubGlobal('fetch', fetchMock);

		const keys = await management.apiKeys();
		expect(keys).toMatchObject([{ id: 'key_1', name: 'CI' }]);
		expect(onUnauthorized).toHaveBeenCalledTimes(1);
		expect(fetchMock.mock.calls[1][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/api-keys'
		);
		expect((fetchMock.mock.calls[1][1] as RequestInit).headers).toMatchObject({
			Authorization: 'Bearer refreshed'
		});

		await expect(management.createApiKey('Deploys')).rejects.toMatchObject({
			status: 403,
			code: 'LIMIT_EXCEEDED',
			message: 'This workspace has reached its limit of 3 API keys.'
		});
		expect(onLimit).toHaveBeenCalledTimes(1);

		const resumed = await core.resume('run/1');
		expect(resumed).toEqual({ data: undefined, cursor: '000000000777' });
		expect(fetchMock.mock.calls[3][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/instances/run%2F1/resume'
		);

		const states = await core.runStates();
		expect(states).toEqual({
			data: [{ workflowId: 'wf_1', stateSchema: {} }],
			cursor: '000000000778'
		});
		expect(typeof runtimeApi.api.listApiKeys).toBe('function');
	});

	it('routes DSL 4.0 Studio, Agent catalog, workflow CRUD/compile/execute, and REPL eval with exact envelopes', async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						groups: [
							{
								agent: {
									id: 'http',
									name: 'HTTP',
									description: 'HTTP client',
									supportsConnections: true,
									integrationIds: ['http_bearer'],
									hasSideEffects: true,
									capabilityCount: 1,
									published: false
								},
								capabilities: [
									{ id: 'http-request', name: 'HTTP Request', tags: [], hasSideEffects: true }
								],
								nextCursor: null
							}
						],
						nextCursor: null
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						agents: [
							{
								id: 'http',
								name: 'HTTP',
								description: 'HTTP client',
								hasSideEffects: true,
								supportsConnections: true,
								integrationIds: ['http_bearer'],
								capabilities: []
							}
						],
						notFound: [{ agentId: 'gone', capabilityId: 'x' }]
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						data: {
							id: 'wf/1',
							name: 'Lisp Flow',
							description: '',
							created: '2026-11-29T00:00:00Z',
							updated: '2026-11-29T00:00:00Z',
							currentVersionNumber: 1,
							lastVersionNumber: 1,
							lispSource: '(ns a) (defn run [d] d)',
							layoutSidecar: null
						}
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						workflowId: 'wf/1',
						version: '2',
						compilation: { status: 'queued' }
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						workflowId: 'wf/1',
						version: '2',
						recompiled: true
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						data: { instanceId: 'run_1', status: 'running' }
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						value: 42,
						compileMs: 1,
						execMs: 1
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: false,
						diagnostics: [{ code: 'L001', severity: 'error', message: 'Syntax error' }],
						error: 'Syntax error',
						compileMs: 1,
						execMs: 0
					}),
					{ status: 200 }
				)
			);
		vi.stubGlobal('fetch', fetchMock);

		const found = await core.searchCapabilities({ q: ' req ', perAgent: 3, limit: 10 });
		expect(found.groups[0].agent.id).toBe('http');
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/capabilities/search?per_agent=3&q=req&limit=10'
		);

		const refs = [
			{ agentId: 'http', capabilityId: 'http-request' },
			{ agentId: 'gone', capabilityId: 'x' }
		];
		const schemas = await core.capabilitySchemas(refs);
		expect(schemas.agents[0]).toMatchObject({ id: 'http', hasSideEffects: true });
		expect(schemas.notFound).toEqual([{ agentId: 'gone', capabilityId: 'x' }]);
		expect(fetchMock.mock.calls[1][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/capabilities/schemas'
		);
		const init = fetchMock.mock.calls[1][1] as RequestInit;
		expect(init.method).toBe('POST');
		expect(JSON.parse(init.body as string)).toEqual({ capabilities: refs });

		const wf = await core.workflowDetail('wf/1');
		expect(wf.lispSource).toContain('(defn run');
		expect(fetchMock.mock.calls[2][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1'
		);

		const upd = await core.updateWorkflow('wf/1', { lispSource: '(ns a)' });
		expect(upd.version).toBe('2');
		expect(fetchMock.mock.calls[3][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1/update'
		);

		// Must interpolate wf%2F1 and version 2 cleanly (avoiding generated 3-arg compileWorkflowHandler bug)
		const comp = await core.compileWorkflow('wf/1', 2);
		expect(comp.recompiled).toBe(true);
		expect(fetchMock.mock.calls[4][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1/versions/2/compile'
		);

		const execRes = await core.executeWorkflow('wf/1', {
			inputs: { data: { amount: 50 }, variables: {} }
		});
		expect(execRes).toEqual({ instanceId: 'run_1', status: 'running' });

		const replOk = await core.replEval({ source: '(+ 10 32)' });
		expect(replOk.success).toBe(true);
		expect(replOk.value).toBe(42);

		// HTTP 200 { success: false, diagnostics } must NOT throw
		const replErr = await core.replEval({ source: '(+ 1' });
		expect(replErr.success).toBe(false);
		expect(replErr.error).toBe('Syntax error');
		expect(replErr.diagnostics).toHaveLength(1);
	});

	it("pages the agent catalog: agents, one agent's capabilities, never the old full list", async () => {
		const agent = {
			id: 'xero',
			name: 'Xero',
			description: 'Accounting',
			supportsConnections: true,
			integrationIds: ['xero_oauth'],
			hasSideEffects: true,
			capabilityCount: 120,
			published: false
		};
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ agents: [agent], nextCursor: 'MDp4ZXJv' }), { status: 200 })
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						agent,
						capabilities: [
							{ id: 'create-invoice', name: 'Create invoice', tags: [], hasSideEffects: true }
						],
						nextCursor: null
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(JSON.stringify({ error: 'invalid_query', message: 'Bad cursor' }), {
					status: 400
				})
			);
		vi.stubGlobal('fetch', fetchMock);

		// Without a limit the server would answer the old full list: a page always sends one.
		const page = await core.agentsPage();
		expect(page.agents.map((a) => a.id)).toEqual(['xero']);
		expect(page.nextCursor).toBe('MDp4ZXJv');
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/agents?limit=50'
		);

		const caps = await core.agentCapabilities('xero', { q: 'invoice', cursor: 'MTpjcmVhdGU' });
		expect(caps.capabilities.map((c) => c.id)).toEqual(['create-invoice']);
		expect(fetchMock.mock.calls[1][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/agents/xero/capabilities?q=invoice&cursor=MTpjcmVhdGU'
		);

		await expect(core.agentsPage({ cursor: 'nope' })).rejects.toMatchObject({
			status: 400,
			code: 'invalid_query'
		});
	});

	it('management.revokeUserKeys posts to /api-keys/users/{user_id}/revoke and parses { revoked } JSON', async () => {
		const fetchMock = vi.fn().mockResolvedValueOnce(
			new Response(JSON.stringify({ revoked: 2 }), {
				status: 200,
				headers: { 'content-type': 'application/json' }
			})
		);
		vi.stubGlobal('fetch', fetchMock);

		const res = await management.revokeUserKeys('usr/1');
		expect(res).toEqual({ revoked: 2 });
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/api-keys/users/usr%2F1/revoke'
		);
		expect((fetchMock.mock.calls[0][1] as RequestInit).method).toBe('POST');
	});

	it('core.uploadBlob skips PUT /content when upload-init returns already_ready and throws BLOB_INVALID_STATE when uploadBlobContent has no uploadUrl', async () => {
		const existingRef: BlobRef = {
			$runtaraBlob: 'blob_existing',
			filename: 'report.csv',
			contentType: 'text/csv',
			sizeBytes: 12,
			sha256: 'abc'
		};
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						blobId: 'blob_existing',
						uploadMode: 'already_ready',
						uploadUrl: null,
						alreadyReady: true,
						blobRef: existingRef,
						maxBytes: 1024,
						expiresAt: '2026-12-29T00:00:00Z'
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						blobId: 'blob_existing_2',
						uploadMode: 'already_ready',
						uploadUrl: null,
						alreadyReady: true,
						blobRef: null,
						maxBytes: 1024,
						expiresAt: '2026-12-29T00:00:00Z'
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(new Response(JSON.stringify(existingRef), { status: 200 }));
		vi.stubGlobal('fetch', fetchMock);

		const file = new File(['hello,world\n'], 'report.csv', { type: 'text/csv' });
		const ref1 = await core.uploadBlob(file, { idempotencyKey: 'idem-1' });
		expect(ref1).toEqual(existingRef);
		expect(fetchMock).toHaveBeenCalledTimes(1);
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/blobs/upload-init'
		);

		// When already_ready omits blobRef, falls back to commitBlobUpload without PUT /content
		const ref2 = await core.uploadBlob(file, { idempotencyKey: 'idem-2' });
		expect(ref2).toEqual(existingRef);
		expect(fetchMock).toHaveBeenCalledTimes(3);
		expect(fetchMock.mock.calls[2][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/blobs/blob_existing_2/commit'
		);

		await expect(
			core.uploadBlobContent(
				{ blobId: 'blob_existing', uploadMode: 'already_ready', uploadUrl: null },
				file,
				'text/csv'
			)
		).rejects.toMatchObject({ status: 400, code: 'BLOB_INVALID_STATE' });
	});

	it('forwards spaceAiUsage filters, compilationProgress, forceRecompile, saveWorkflowSource memoryMb, and renewInvitation', async () => {
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						data: { totals: { calls: 1 }, byModel: [], byWorkflow: [] }
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						status: 'in_progress',
						stage: 'building',
						stageIndex: 3,
						totalStages: 5,
						message: 'Compiling workflow'
					}),
					{ status: 200, headers: { 'content-type': 'application/json' } }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						workflowId: 'wf/1',
						version: '3',
						recompiled: true
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						success: true,
						data: { version: 3, createdVersion: false, checksum: 'sum', warnings: [], saved: true }
					}),
					{ status: 200 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						id: 'inv/1',
						email: 'ada@acme.test',
						role: 'member',
						invitedAt: '2026-12-28T00:00:00Z',
						invitedBy: 'usr_1',
						expiresAt: '2027-01-04T00:00:00Z',
						link: 'https://app.example.com/invite/new-token'
					}),
					{ status: 200, headers: { 'content-type': 'application/json' } }
				)
			);
		vi.stubGlobal('fetch', fetchMock);

		await core.spaceAiUsage('sp/1', {
			cut: 'cut_1',
			since: '2026-12-21T00:00:00Z',
			until: '2026-12-28T23:59:59Z',
			workflowId: 'wf_1'
		});
		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/spaces/sp%2F1/ai-usage?cut=cut_1&since=2026-12-21T00%3A00%3A00Z&until=2026-12-28T23%3A59%3A59Z&workflowId=wf_1'
		);

		const progress = await core.compilationProgress('wf/1', 3);
		expect(progress).toMatchObject({
			status: 'in_progress',
			stage: 'building',
			stageIndex: 3,
			totalStages: 5
		});
		expect(fetchMock.mock.calls[1][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1/versions/3/compilation-progress'
		);

		const compiled = await core.compileWorkflow('wf/1', 3, { forceRecompile: true });
		expect(compiled.recompiled).toBe(true);
		expect(fetchMock.mock.calls[2][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1/versions/3/compile?forceRecompile=true'
		);

		await core.saveWorkflowSource('wf/1', {
			source: '(ns x)',
			base: { version: 3, checksum: 'old' },
			memoryMb: 512
		});
		expect(fetchMock.mock.calls[3][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/wf%2F1/source'
		);
		expect(JSON.parse((fetchMock.mock.calls[3][1] as RequestInit).body as string)).toEqual({
			source: '(ns x)',
			base: { version: 3, checksum: 'old' },
			memoryMb: 512
		});

		const renewed = await management.renewInvitation('inv/1');
		expect(renewed).toMatchObject({
			id: 'inv/1',
			link: 'https://app.example.com/invite/new-token'
		});
		expect(fetchMock.mock.calls[4][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/people/invitations/inv%2F1/renew'
		);
		expect((fetchMock.mock.calls[4][1] as RequestInit).method).toBe('POST');
	});
});

describe('plainRefusal', () => {
	it('puts all 22 permissions in plain words without falling back to "do that", and leaves other errors alone', async () => {
		const { plainRefusal } = await import('./client');
		const allPermissions: Permission[] = [
			'workflow:read',
			'workflow:create',
			'workflow:update',
			'workflow:delete',
			'workflow:execute',
			'workflow:folder_rename',
			'invocation_history:read',
			'invocation_history:delete',
			'database:read',
			'database:create',
			'database:update',
			'database:delete',
			'trigger:read',
			'trigger:create',
			'trigger:update',
			'trigger:delete',
			'connection:read',
			'connection:create',
			'connection:update',
			'connection:delete',
			'analytics:read',
			'user_management:access'
		];
		for (const perm of allPermissions) {
			const msg = plainRefusal(403, `Your role does not permit ${perm}`);
			expect(msg).not.toContain('do that');
			expect(msg).toMatch(
				/^Your role here does not let you .+\. An owner or admin can change your role\.$/
			);
		}
		expect(plainRefusal(403, 'Your role does not permit workflow:execute')).toBe(
			'Your role here does not let you run workflows. An owner or admin can change your role.'
		);
		const msg = plainRefusal(403, 'Only an owner may change an owner.');
		expect(msg).toBe('Only an owner may change an owner.');
		expect(plainRefusal(400, 'does not permit workflow:execute')).toBe(
			'does not permit workflow:execute'
		);
	});
});

describe('403 TENANT_NOT_READY and migrated runtimeApi query handling', () => {
	beforeEach(() => {
		setApiBase('https://api.example.com');
		configureRequests({
			tenant: 'org_acme',
			strip: false,
			token: () => Promise.resolve('tok_initial'),
			onTenantNotReady: undefined
		});
		setPlaceholderSpace(null);
	});

	afterEach(() => {
		setPlaceholderSpace(null);
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it('fires onTenantNotReady and throws ApiRequestError(403, TENANT_NOT_READY) for both error and code payloads', async () => {
		const onTenantNotReady = vi.fn();
		configureRequests({ onTenantNotReady });
		const fetchMock = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						error: 'TENANT_NOT_READY',
						message: 'this tenant is not ready to be served'
					}),
					{ status: 403 }
				)
			)
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({
						code: 'TENANT_NOT_READY',
						message: 'still starting'
					}),
					{ status: 403 }
				)
			);
		vi.stubGlobal('fetch', fetchMock);

		await expect(access.me()).rejects.toMatchObject({
			status: 403,
			code: 'TENANT_NOT_READY',
			message: 'This workspace is still starting up. Try again in a moment.'
		});
		await expect(core.spaces()).rejects.toMatchObject({
			status: 403,
			code: 'TENANT_NOT_READY',
			message: 'This workspace is still starting up. Try again in a moment.'
		});
		expect(onTenantNotReady).toHaveBeenCalledTimes(2);
	});

	it('strips placeholderSpaceId (and cut) and keeps core.run lean unless full: true is passed', async () => {
		setPlaceholderSpace('__headless__');
		const fetchMock = vi.fn((...args: [string | URL | Request, RequestInit?]) => {
			void args;
			return Promise.resolve(
				new Response(JSON.stringify({ success: true, data: {} }), { status: 200 })
			);
		});
		vi.stubGlobal('fetch', fetchMock);

		await core.workflows({ spaceId: '__headless__', cut: 'c1', q: '', page: 0 });
		await core.run('run/1');
		await core.run('run/1', { full: true });

		expect(fetchMock.mock.calls[0][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows?view=summary&page=0'
		);
		expect(fetchMock.mock.calls[1][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/instances/run%2F1'
		);
		expect(fetchMock.mock.calls[2][0]).toBe(
			'https://api.example.com/api/runtime/org_acme/workflows/instances/run%2F1?full=true'
		);
	});
});
