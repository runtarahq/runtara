import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { access, ApiRequestError, authHeaders, requestContext } from '#lib/api/client.js';
import type { Me } from '#lib/api/types.js';
import type { Auth } from './auth';
import { resolveConfig } from './config';
import { notices } from './notices.svelte';
import { limitNotice } from './limits';
import { chooseAgain, resolveWorkspace, session, startSession } from './session.svelte';

function makeAuth(overrides: Partial<Auth> = {}): Auth {
	const mode = overrides.mode ?? 'oidc';
	return {
		mode,
		canSignOut: mode === 'oidc',
		user: () => ({ name: 'Lena', email: 'lena@acme.example' }),
		token: () => Promise.resolve('tok'),
		recoverUnauthorized: () => Promise.resolve(false),
		signOut: () => Promise.resolve(),
		...overrides
	};
}

function makeMe(orgId: string, name = 'Lena'): Me {
	return {
		org_id: orgId,
		user_id: 'u_1',
		email: 'lena@acme.example',
		name,
		role: 'owner',
		scope: 'all',
		permissions: {}
	};
}

describe('notices for a limit the workspace reached (LIMIT_EXCEEDED)', () => {
	it('name a count limit in words, with its maximum', () => {
		expect(limitNotice({ limit: 'maxWorkflows', maximum: 5 })).toEqual({
			title: 'Limit reached',
			text: 'This workspace has reached its limit of 5 workflows.'
		});
		expect(limitNotice({ limit: 'maxApiKeys', maximum: 3 }).text).toBe(
			'This workspace has reached its limit of 3 API keys.'
		);
	});
	it('say when to try a rate or concurrency limit again', () => {
		expect(
			limitNotice({ limit: 'apiRequestsPerMinute', maximum: 600, retryAfterSeconds: 12 })
		).toEqual({
			title: 'Too many API requests',
			text: 'This workspace may make at most 600 API requests a minute. Try again in 12 s.'
		});
		expect(limitNotice({ limit: 'compilationsPerHour', maximum: 30 }).text).toBe(
			'This workspace may make at most 30 workflow builds an hour. Try again shortly.'
		);
		expect(limitNotice({ limit: 'workflowCallsPerMinute', maximum: 100 }).title).toBe(
			'Too many workflow calls'
		);
		expect(
			limitNotice({ limit: 'maxConcurrentExecutions', maximum: 4, retryAfterSeconds: 1 })
		).toEqual({
			title: 'Too many runs at once',
			text: 'This workspace may run at most 4 workflows at the same time. Try again in 1 s.'
		});
	});
	it('name a limit it does not know by its name', () => {
		expect(limitNotice({ limit: 'maxSomethingNew', maximum: 7 }).text).toBe(
			'This workspace has reached its maxSomethingNew limit (7).'
		);
	});
});

describe('session lifecycle (13, Part 0)', () => {
	let reloadMock: ReturnType<typeof vi.fn>;
	let windowListeners: Map<string, Set<EventListenerOrEventListenerObject>>;
	let docListeners: Map<string, Set<EventListenerOrEventListenerObject>>;

	beforeEach(() => {
		const store = new Map<string, string>();
		reloadMock = vi.fn();
		windowListeners = new Map();
		docListeners = new Map();
		vi.stubGlobal('localStorage', {
			getItem: (k: string) => store.get(k) ?? null,
			setItem: (k: string, v: string) => void store.set(k, v),
			removeItem: (k: string) => void store.delete(k),
			clear: () => store.clear()
		});
		vi.stubGlobal(
			'addEventListener',
			vi.fn((type: string, fn: EventListenerOrEventListenerObject) => {
				if (!windowListeners.has(type)) windowListeners.set(type, new Set());
				windowListeners.get(type)!.add(fn);
			})
		);
		vi.stubGlobal(
			'removeEventListener',
			vi.fn((type: string, fn: EventListenerOrEventListenerObject) => {
				windowListeners.get(type)?.delete(fn);
			})
		);
		vi.stubGlobal('document', {
			addEventListener: vi.fn((type: string, fn: EventListenerOrEventListenerObject) => {
				if (!docListeners.has(type)) docListeners.set(type, new Set());
				docListeners.get(type)!.add(fn);
			}),
			removeEventListener: vi.fn((type: string, fn: EventListenerOrEventListenerObject) => {
				docListeners.get(type)?.delete(fn);
			}),
			visibilityState: 'visible'
		});
		vi.stubGlobal('location', {
			reload: reloadMock,
			href: 'https://app.example/',
			pathname: '/'
		});

		notices.length = 0;
		session.phase = 'starting';
		session.me = null;
		session.tenants = [];
		session.tenant = null;
		session.serverVersion = null;
	});

	afterEach(() => {
		vi.useRealTimers();
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
		notices.length = 0;
	});

	it('warns once via notify on server version mismatch and skips dev console version', async () => {
		vi.spyOn(access, 'health').mockResolvedValue({
			status: 200,
			body: { status: 'ok', version: '2.0.0' }
		});
		vi.spyOn(access, 'me').mockResolvedValue(makeMe('org_acme'));

		const cfg = resolveConfig({ tenantId: 'org_acme', version: '1.0.0' }, {});
		await startSession(makeAuth({ mode: 'local' }), cfg);

		expect(session.serverVersion).toBe('2.0.0');
		expect(session.phase).toBe('ready');
		expect(notices).toHaveLength(1);
		expect(notices[0]).toMatchObject({
			tone: 'warning',
			sticky: true,
			key: 'version',
			title: 'This console was not built for this server',
			text: 'Console 1.0.0, server 2.0.0. Some pages may not work.'
		});

		// Second startSession with same key does not duplicate the notice
		await startSession(makeAuth({ mode: 'local' }), cfg);
		expect(notices).toHaveLength(1);

		// 'dev' console version skips compatibility warning
		notices.length = 0;
		const devCfg = resolveConfig({ tenantId: 'org_acme', version: 'dev' }, {});
		await startSession(makeAuth({ mode: 'local' }), devCfg);
		expect(notices).toHaveLength(0);
	});

	it('shows a LIMIT_EXCEEDED refusal as an error notice naming the limit, once per limit', async () => {
		vi.spyOn(access, 'health').mockResolvedValue({
			status: 200,
			body: { status: 'ok', version: '1.0.0' }
		});
		vi.spyOn(access, 'me').mockResolvedValue(makeMe('org_acme'));
		const cfg = resolveConfig({ tenantId: 'org_acme', version: '1.0.0' }, {});
		await startSession(makeAuth({ mode: 'local' }), cfg);
		expect(notices).toHaveLength(0);

		const refusal = {
			code: 'LIMIT_EXCEEDED' as const,
			message: 'This tenant has reached its maxWorkflows limit (5).',
			limit: 'maxWorkflows',
			maximum: 5
		};
		requestContext().onLimit?.(refusal);
		requestContext().onLimit?.(refusal);
		expect(notices).toHaveLength(1);
		expect(notices[0]).toMatchObject({
			tone: 'error',
			key: 'limit:maxWorkflows',
			title: 'Limit reached',
			text: 'This workspace has reached its limit of 5 workflows.'
		});
	});

	it('enters maintenance on 503 health and cleans up polling on 200 recovery', async () => {
		vi.useFakeTimers();
		const healthSpy = vi.spyOn(access, 'health').mockResolvedValueOnce({ status: 503, body: null });
		const tenantsSpy = vi.spyOn(access, 'myTenants');
		const meSpy = vi.spyOn(access, 'me');

		const cfg = resolveConfig({ tenantId: 'org_acme', version: '1.0.0' }, {});
		await startSession(makeAuth(), cfg);

		expect(session.phase).toBe('maintenance');
		expect(tenantsSpy).not.toHaveBeenCalled();
		expect(meSpy).not.toHaveBeenCalled();
		expect(reloadMock).not.toHaveBeenCalled();

		healthSpy.mockResolvedValueOnce({
			status: 200,
			body: { status: 'ok', version: '1.0.0' }
		});
		await vi.advanceTimersByTimeAsync(30_000);
		expect(reloadMock).toHaveBeenCalledTimes(1);

		// Polling was cleared on 200 recovery; advancing further does not poll again
		await vi.advanceTimersByTimeAsync(60_000);
		expect(healthSpy).toHaveBeenCalledTimes(2);
	});

	it('cleans up maintenance interval and listeners when leaving maintenance for lookup-failed or ready (R5-7)', async () => {
		vi.useFakeTimers();
		const healthSpy = vi.spyOn(access, 'health').mockResolvedValue({
			status: 200,
			body: { status: 'ok', version: '1.0.0' }
		});
		vi.spyOn(access, 'myTenants').mockImplementation(() => {
			requestContext().onUnavailable?.();
			return Promise.reject(new ApiRequestError(503, 'unavailable', 'Runtara is being updated.'));
		});

		const cfg = resolveConfig({ version: '1.0.0' }, {});
		await startSession(makeAuth(), cfg);

		// 503 on /me/tenants leaves resolveWorkspace in lookup-failed; maintenance timers/listeners must be cleaned up.
		expect(session.phase).toBe('lookup-failed');
		expect(windowListeners.get('online')?.size ?? 0).toBe(0);
		expect(docListeners.get('visibilitychange')?.size ?? 0).toBe(0);

		healthSpy.mockClear();
		await vi.advanceTimersByTimeAsync(90_000);
		expect(healthSpy).not.toHaveBeenCalled();
		expect(reloadMock).not.toHaveBeenCalled();

		// Also verify listeners guard on session.phase !== 'maintenance' if phase is overwritten externally
		requestContext().onUnavailable?.();
		expect(session.phase).toBe('maintenance');
		expect(windowListeners.get('online')?.size).toBe(1);
		expect(docListeners.get('visibilitychange')?.size).toBe(1);

		session.phase = 'ready';
		for (const fn of [...(windowListeners.get('online') ?? [])]) {
			if (typeof fn === 'function') fn(new Event('online'));
		}
		await vi.advanceTimersByTimeAsync(0);
		expect(healthSpy).not.toHaveBeenCalled();
		expect(windowListeners.get('online')?.size ?? 0).toBe(0);
		expect(docListeners.get('visibilitychange')?.size ?? 0).toBe(0);
	});

	it('openWorkspace fails closed to lookup-failed with session.me = null on non-NOT_A_MEMBER and non-503 errors (R5-7)', async () => {
		const meAcme = makeMe('org_acme', 'Lena Acme');
		vi.spyOn(access, 'health').mockResolvedValue({
			status: 200,
			body: { status: 'ok', version: '1.0.0' }
		});
		const meSpy = vi.spyOn(access, 'me').mockResolvedValueOnce(meAcme);

		const cfgAcme = resolveConfig({ tenantId: 'org_acme', version: '1.0.0' }, {});
		await startSession(makeAuth({ mode: 'local' }), cfgAcme);
		expect(session.phase).toBe('ready');
		expect(session.tenant).toBe('org_acme');
		expect(session.me).toEqual(meAcme);

		// Same tenant reload where access.me fails with a network error -> fails closed
		meSpy.mockRejectedValueOnce(new Error('network blip'));
		await resolveWorkspace();
		expect(session.phase).toBe('lookup-failed');
		expect(session.me).toBeNull();

		// Switching to a different tenant where access.me returns 500 -> fails closed
		const cfgBeta = resolveConfig({ tenantId: 'org_beta', version: '1.0.0' }, {});
		meSpy.mockRejectedValueOnce(new ApiRequestError(500, 'internal_error', 'Server error'));
		await startSession(makeAuth({ mode: 'local' }), cfgBeta);
		expect(session.tenant).toBe('org_beta');
		expect(session.phase).toBe('lookup-failed');
		expect(session.me).toBeNull();

		// 503 on access.me stays in maintenance (does not overwrite with lookup-failed)
		meSpy.mockImplementationOnce(() => {
			requestContext().onUnavailable?.();
			return Promise.reject(new ApiRequestError(503, 'unavailable', 'Runtara is being updated.'));
		});
		await resolveWorkspace();
		expect(session.phase).toBe('maintenance');
	});

	it('chooseAgain sets pick on success and lookup-failed on error', async () => {
		const tenants = [
			{ id: 'org_acme', name: null, role: 'owner' },
			{ id: 'org_beta', name: null, role: 'member' }
		];
		const tenantsSpy = vi
			.spyOn(access, 'myTenants')
			.mockResolvedValueOnce({ tenants })
			.mockRejectedValueOnce(new Error('boom'));

		await chooseAgain();
		expect(session.tenants).toEqual(tenants);
		expect(session.phase).toBe('pick');

		await chooseAgain();
		expect(session.phase).toBe('lookup-failed');
		expect(tenantsSpy).toHaveBeenCalledTimes(2);
	});

	it('trust_proxy mode discovers workspaces via /me/tenants, sets X-Requested-With, and avoids NOT_A_MEMBER loops', async () => {
		vi.spyOn(access, 'health').mockResolvedValue({
			status: 200,
			body: { status: 'ok', version: '1.0.0' }
		});
		const tenantsSpy = vi.spyOn(access, 'myTenants').mockResolvedValueOnce({ tenants: [] });
		const meSpy = vi.spyOn(access, 'me');

		// 1. Non-member behind proxy (no tenantId pinned) lands cleanly on no-access without calling /me.
		const cfg = resolveConfig({ authMode: 'trust_proxy', version: '1.0.0' }, {});
		await startSession(makeAuth({ mode: 'trust_proxy', token: () => Promise.resolve(null) }), cfg);
		expect(session.phase).toBe('no-access');
		expect(tenantsSpy).toHaveBeenCalledTimes(1);
		expect(meSpy).not.toHaveBeenCalled();
		expect(await authHeaders()).toEqual({ 'X-Requested-With': 'XMLHttpRequest' });

		// 2. Member with one workspace opens it; subsequent 403 NOT_A_MEMBER re-checks /me/tenants and settles on no-access.
		tenantsSpy
			.mockResolvedValueOnce({ tenants: [{ id: 'acme', name: 'Acme', role: 'owner' }] })
			.mockResolvedValueOnce({ tenants: [] });
		meSpy.mockResolvedValueOnce(makeMe('acme'));
		await resolveWorkspace();
		expect(session.phase).toBe('ready');
		expect(session.tenant).toBe('acme');

		// Simulate mid-session removal from the workspace.
		requestContext().onNotMember?.();
		await vi.waitFor(() => expect(session.phase).toBe('no-access'));
		expect(tenantsSpy).toHaveBeenCalledTimes(3);

		// 3. Member with multiple workspaces lands on workspace picker.
		tenantsSpy.mockResolvedValueOnce({
			tenants: [
				{ id: 'acme', name: 'Acme', role: 'owner' },
				{ id: 'beta', name: 'Beta', role: 'member' }
			]
		});
		await resolveWorkspace();
		expect(session.phase).toBe('pick');
		expect(session.tenants).toHaveLength(2);

		// 4. Local mode never sends X-Requested-With and skips /me/tenants even when NOT_A_MEMBER happens.
		const localCfg = resolveConfig({ authMode: 'local', version: '1.0.0' }, {});
		meSpy.mockRejectedValueOnce(new ApiRequestError(403, 'NOT_A_MEMBER', 'Not a member'));
		await startSession(makeAuth({ mode: 'local', token: () => Promise.resolve(null) }), localCfg);
		expect(await authHeaders()).toEqual({});
		expect(session.phase).toBe('no-access');
		expect(tenantsSpy).toHaveBeenCalledTimes(4);
	});

	it('transitions to tenant-not-ready on 403 TENANT_NOT_READY without overwriting with lookup-failed', async () => {
		vi.spyOn(access, 'health').mockResolvedValue({
			status: 200,
			body: { status: 'ok', version: '1.0.0' }
		});
		const meSpy = vi.spyOn(access, 'me').mockImplementationOnce(() => {
			requestContext().onTenantNotReady?.();
			return Promise.reject(
				new ApiRequestError(
					403,
					'TENANT_NOT_READY',
					'This workspace is still starting up. Try again in a moment.'
				)
			);
		});

		const cfg = resolveConfig({ tenantId: 'org_acme', version: '1.0.0' }, {});
		await startSession(makeAuth({ mode: 'local' }), cfg);

		expect(session.phase).toBe('tenant-not-ready');
		expect(session.me).toBeNull();

		// Retrying once the tenant is ready transitions cleanly to ready
		meSpy.mockResolvedValueOnce(makeMe('org_acme'));
		await resolveWorkspace();
		expect(session.phase).toBe('ready');
		expect(session.me?.org_id).toBe('org_acme');
	});

	it('chooseAgain preserves tenant-not-ready on 403 TENANT_NOT_READY instead of overwriting with lookup-failed', async () => {
		vi.spyOn(access, 'health').mockResolvedValue({
			status: 200,
			body: { status: 'ok', version: '1.0.0' }
		});
		vi.spyOn(access, 'me').mockResolvedValueOnce(makeMe('org_acme'));
		const cfg = resolveConfig({ tenantId: 'org_acme', version: '1.0.0' }, {});
		await startSession(makeAuth({ mode: 'local' }), cfg);
		expect(session.phase).toBe('ready');

		vi.spyOn(access, 'myTenants').mockImplementationOnce(() => {
			requestContext().onTenantNotReady?.();
			return Promise.reject(
				new ApiRequestError(
					403,
					'TENANT_NOT_READY',
					'This workspace is still starting up. Try again in a moment.'
				)
			);
		});

		await chooseAgain();
		expect(session.phase).toBe('tenant-not-ready');
		expect(session.me).toBeNull();
	});
});
