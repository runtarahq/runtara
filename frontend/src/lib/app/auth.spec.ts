import { afterEach, describe, expect, it, vi } from 'vitest';
import { currentBackPath, startAuth } from './auth';
import { resolveConfig } from './config';

const hoisted = vi.hoisted(() => ({
	instances: [] as {
		settings: Record<string, unknown>;
	}[],
	next: {
		getUser: vi.fn<() => Promise<unknown>>(),
		signinSilent: vi.fn<() => Promise<unknown>>(),
		signinRedirect: vi.fn<(opts?: unknown) => Promise<void>>(),
		signinRedirectCallback: vi.fn<() => Promise<unknown>>(),
		removeUser: vi.fn<() => Promise<void>>(),
		signoutRedirect: vi.fn<() => Promise<void>>(),
		addUserLoaded: vi.fn<(cb: (u: unknown) => void) => void>()
	}
}));

vi.mock('oidc-client-ts', () => {
	class WebStorageStateStore {
		constructor(public opts: { store: unknown }) {}
	}
	class UserManager {
		settings: Record<string, unknown>;
		getUser = () => hoisted.next.getUser();
		signinSilent = () => hoisted.next.signinSilent();
		signinRedirect = (opts?: unknown) => hoisted.next.signinRedirect(opts);
		signinRedirectCallback = () => hoisted.next.signinRedirectCallback();
		removeUser = () => hoisted.next.removeUser();
		signoutRedirect = () => hoisted.next.signoutRedirect();
		events = { addUserLoaded: (cb: (u: unknown) => void) => hoisted.next.addUserLoaded(cb) };
		constructor(settings: Record<string, unknown>) {
			this.settings = settings;
			hoisted.instances.push(this);
		}
	}
	return { UserManager, WebStorageStateStore };
});

describe('auth and OIDC hardening', () => {
	afterEach(() => {
		hoisted.instances.length = 0;
		Object.values(hoisted.next).forEach((fn) => fn.mockReset());
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it('strips trailing slashes from oidc authority in resolveConfig', () => {
		const c = resolveConfig(
			{ oidcAuthority: 'https://auth.example.com///', oidcClientId: 'c', oidcAudience: 'a' },
			{}
		);
		expect(c.oidc.authority).toBe('https://auth.example.com');
	});

	it('preserves deep link path/query/hash while stripping transient auth params', () => {
		expect(
			currentBackPath('https://app.example/s/finance?region=dach&code=abc&state=xyz#tab')
		).toBe('/s/finance?region=dach#tab');
		expect(currentBackPath('https://app.example//evil.com')).toBe('/');
	});

	it('uses sessionStorage, strips authority slashes, blocks open redirect callback, and handles 401 recovery', async () => {
		const sessionStore = {} as Storage;
		const replaceState = vi.fn();
		vi.stubGlobal('window', { sessionStorage: sessionStore });
		vi.stubGlobal('location', {
			origin: 'https://app.example',
			href: 'https://app.example/waiting?d=act_1&code=c1&state=s1'
		});
		vi.stubGlobal('history', { replaceState });

		const expiredUser = {
			expired: true,
			access_token: 'old_tok',
			profile: { name: 'Lena', email: 'lena@acme.example' }
		};
		const freshUser = {
			expired: false,
			access_token: 'fresh_tok',
			profile: { name: 'Lena', email: 'lena@acme.example' }
		};

		hoisted.next.signinRedirectCallback.mockResolvedValue({ state: { back: '//evil.com' } });
		hoisted.next.getUser.mockResolvedValue(freshUser);
		hoisted.next.signinSilent.mockReset();
		hoisted.next.signinRedirect.mockResolvedValue(undefined);
		hoisted.next.removeUser.mockResolvedValue(undefined);
		hoisted.next.addUserLoaded.mockReset();

		const config = resolveConfig(
			{
				authMode: 'oidc',
				oidcAuthority: 'https://idp.example.com///',
				oidcClientId: 'cid',
				oidcAudience: 'aud'
			},
			{}
		);

		const auth = await startAuth(config);
		expect(auth).not.toBeNull();
		expect(replaceState).toHaveBeenCalledWith(null, '', '/');
		const settings = hoisted.instances[0].settings as {
			authority: string;
			scope: string;
			metadata?: unknown;
			extraQueryParams: unknown;
			userStore: { opts: { store: unknown } };
		};
		// Any OIDC provider: its endpoints come from discovery, and renewal is by refresh token.
		expect(settings.authority).toBe('https://idp.example.com');
		expect(settings.metadata).toBeUndefined();
		expect(settings.scope).toBe('openid email profile offline_access');
		expect(settings.extraQueryParams).toEqual({ audience: 'aud' });
		expect(settings.userStore.opts.store).toBe(sessionStore);

		// Simulate user becoming expired and signinSilent failing -> token() returns null, never expired token
		const loadedCb = hoisted.next.addUserLoaded.mock.calls[0][0] as (u: typeof expiredUser) => void;
		loadedCb(expiredUser);
		hoisted.next.signinSilent.mockRejectedValueOnce(new Error('login_required'));
		expect(await auth!.token()).toBeNull();

		// recoverUnauthorized() deduplicates concurrent calls, calls removeUser + signinRedirect when silent fails
		hoisted.next.signinSilent.mockRejectedValueOnce(new Error('login_required'));
		const [r1, r2] = await Promise.all([auth!.recoverUnauthorized(), auth!.recoverUnauthorized()]);
		expect([r1, r2]).toEqual([false, false]);
		expect(hoisted.next.removeUser).toHaveBeenCalledTimes(1);
		expect(hoisted.next.signinRedirect).toHaveBeenCalledTimes(1);

		// When silent renew succeeds, recoverUnauthorized() returns true and updates token
		hoisted.next.signinSilent.mockResolvedValueOnce(freshUser);
		expect(await auth!.recoverUnauthorized()).toBe(true);
		expect(await auth!.token()).toBe('fresh_tok');
	});

	it('returns the none() stub for local mode without constructing UserManager', async () => {
		const config = resolveConfig({ authMode: 'local' }, {});
		const auth = await startAuth(config);
		expect(auth).not.toBeNull();
		expect(auth!.mode).toBe('local');
		expect(auth!.user()).toBeNull();
		expect(await auth!.token()).toBeNull();
		expect(await auth!.recoverUnauthorized()).toBe(false);
		await expect(auth!.signOut()).resolves.toBeUndefined();
		expect(hoisted.instances).toHaveLength(0);
	});

	it('reloads once with a cooldown on 401 in trust_proxy mode without constructing UserManager', async () => {
		vi.useFakeTimers();
		vi.setSystemTime(new Date('2026-12-21T20:00:00Z'));
		const store = new Map<string, string>();
		const reload = vi.fn();
		vi.stubGlobal('window', {
			sessionStorage: {
				getItem: (k: string) => store.get(k) ?? null,
				setItem: (k: string, v: string) => void store.set(k, v),
				removeItem: (k: string) => void store.delete(k)
			}
		});
		vi.stubGlobal('location', { reload, href: 'https://app.example/' });

		const config = resolveConfig({ authMode: 'trust_proxy' }, {});
		const auth = await startAuth(config);
		expect(auth).not.toBeNull();
		expect(auth!.mode).toBe('trust_proxy');
		expect(auth!.canSignOut).toBe(false);
		expect(auth!.user()).toBeNull();
		expect(await auth!.token()).toBeNull();
		await expect(auth!.signOut()).resolves.toBeUndefined();
		expect(hoisted.instances).toHaveLength(0);

		// Concurrent 401s trigger only one reload.
		const [r1, r2] = await Promise.all([auth!.recoverUnauthorized(), auth!.recoverUnauthorized()]);
		expect([r1, r2]).toEqual([false, false]);
		expect(reload).toHaveBeenCalledTimes(1);

		// A fresh page load inside the 10s cooldown does NOT reload-loop if the proxy keeps returning 401.
		const afterReload = await startAuth(config);
		expect(await afterReload!.recoverUnauthorized()).toBe(false);
		expect(reload).toHaveBeenCalledTimes(1);

		// Once the cooldown elapses (real session expiry later), a reload fires again.
		vi.advanceTimersByTime(10_001);
		expect(await afterReload!.recoverUnauthorized()).toBe(false);
		expect(reload).toHaveBeenCalledTimes(2);
		vi.useRealTimers();
	});

	it('enables signOut in trust_proxy mode when logoutUrl is configured and rejects unsafe URLs', async () => {
		const loc = { reload: vi.fn(), href: 'https://app.example/' };
		vi.stubGlobal('location', loc);

		// GCP IAP clear-cookie path
		const iapAuth = await startAuth(
			resolveConfig({ authMode: 'trust_proxy', logoutUrl: '/?gcp-iap-mode=CLEAR_LOGIN_COOKIE' }, {})
		);
		expect(iapAuth!.canSignOut).toBe(true);
		await iapAuth!.signOut();
		expect(loc.href).toBe('/?gcp-iap-mode=CLEAR_LOGIN_COOKIE');

		// Cloudflare Access logout path
		const cfAuth = await startAuth(
			resolveConfig({ authMode: 'trust_proxy', logoutUrl: '/cdn-cgi/access/logout' }, {})
		);
		expect(cfAuth!.canSignOut).toBe(true);
		await cfAuth!.signOut();
		expect(loc.href).toBe('/cdn-cgi/access/logout');

		// Unsafe scheme or protocol-relative URL is ignored (canSignOut stays false)
		for (const bad of ['javascript:alert(1)', '//evil.example/out', 'data:text/html,hi']) {
			const badAuth = await startAuth(
				resolveConfig({ authMode: 'trust_proxy', logoutUrl: bad }, {})
			);
			expect(badAuth!.canSignOut).toBe(false);
		}
	});

	it('throws when OIDC settings are missing or authority strips to empty', async () => {
		const missingCases = [
			{ authMode: 'oidc', oidcClientId: 'cid', oidcAudience: 'aud' },
			{ authMode: 'oidc', oidcAuthority: '///', oidcClientId: 'cid', oidcAudience: 'aud' },
			{ authMode: 'oidc', oidcAuthority: 'https://idp.example', oidcAudience: 'aud' }
		];
		for (const raw of missingCases) {
			const config = resolveConfig(raw, {});
			await expect(startAuth(config)).rejects.toThrow(
				'Sign-in is not configured: set oidcAuthority and oidcClientId.'
			);
		}
	});

	it('preserves valid deep-link state.back on callback and skips callback when code/state absent', async () => {
		const replaceState = vi.fn();
		vi.stubGlobal('window', { sessionStorage: {} as Storage });
		vi.stubGlobal('location', {
			origin: 'https://app.example',
			href: 'https://app.example/?code=c1&state=s1'
		});
		vi.stubGlobal('history', { replaceState });

		const validUser = {
			expired: false,
			access_token: 'tok',
			profile: { name: 'Lena', email: 'lena@acme.example' }
		};
		hoisted.next.signinRedirectCallback.mockResolvedValueOnce({
			state: { back: '/s/finance/payables?view=grouped#section' }
		});
		hoisted.next.getUser.mockResolvedValueOnce(validUser);

		const config = resolveConfig(
			{
				authMode: 'oidc',
				oidcAuthority: 'https://idp.example',
				oidcClientId: 'cid',
				oidcAudience: 'aud'
			},
			{}
		);
		const auth = await startAuth(config);
		expect(auth).not.toBeNull();
		expect(hoisted.next.signinRedirectCallback).toHaveBeenCalledTimes(1);
		expect(replaceState).toHaveBeenCalledWith(null, '', '/s/finance/payables?view=grouped#section');

		// Without code/state, signinRedirectCallback is not called
		vi.stubGlobal('location', {
			origin: 'https://app.example',
			href: 'https://app.example/s/finance'
		});
		hoisted.next.getUser.mockResolvedValueOnce(validUser);
		await startAuth(config);
		expect(hoisted.next.signinRedirectCallback).toHaveBeenCalledTimes(1);
	});

	it('tries signinSilent when getUser() is null and falls back to signinRedirect', async () => {
		vi.stubGlobal('window', { sessionStorage: {} as Storage });
		vi.stubGlobal('location', {
			origin: 'https://app.example',
			href: 'https://app.example/s/marketing?tab=activity'
		});
		vi.stubGlobal('history', { replaceState: vi.fn() });

		const config = resolveConfig(
			{
				authMode: 'oidc',
				oidcAuthority: 'https://idp.example',
				oidcClientId: 'cid',
				oidcAudience: 'aud'
			},
			{}
		);

		// Case A: silent sign-in succeeds
		const silentUser = {
			expired: false,
			access_token: 'silent_tok',
			profile: { name: 'Sam', email: 'sam@acme.example' }
		};
		hoisted.next.getUser.mockResolvedValueOnce(null);
		hoisted.next.signinSilent.mockResolvedValueOnce(silentUser);
		const authSilent = await startAuth(config);
		expect(authSilent).not.toBeNull();
		expect(authSilent!.user()).toEqual({
			name: 'Sam',
			email: 'sam@acme.example'
		});
		expect(await authSilent!.token()).toBe('silent_tok');
		expect(hoisted.next.signinRedirect).not.toHaveBeenCalled();

		// Case B: silent sign-in fails -> redirects with back path and returns null
		hoisted.next.getUser.mockResolvedValueOnce(null);
		hoisted.next.signinSilent.mockRejectedValueOnce(new Error('login_required'));
		hoisted.next.signinRedirect.mockResolvedValueOnce(undefined);
		const authRedirect = await startAuth(config);
		expect(authRedirect).toBeNull();
		expect(hoisted.next.signinRedirect).toHaveBeenCalledWith({
			state: { back: '/s/marketing?tab=activity' }
		});
	});

	it('asks for no audience where none is configured', async () => {
		vi.stubGlobal('window', { sessionStorage: {} as Storage });
		vi.stubGlobal('location', { origin: 'https://app.example', href: 'https://app.example/' });
		vi.stubGlobal('history', { replaceState: vi.fn() });
		hoisted.next.getUser.mockResolvedValueOnce({
			expired: false,
			access_token: 'tok',
			profile: { name: 'Lena', email: 'lena@acme.example' }
		});
		const config = resolveConfig(
			{
				authMode: 'oidc',
				oidcAuthority: 'https://keycloak.example/realms/acme',
				oidcClientId: 'cid'
			},
			{}
		);
		expect(await startAuth(config)).not.toBeNull();
		const settings = hoisted.instances[0].settings as {
			extraQueryParams: unknown;
			extraTokenParams: unknown;
		};
		expect(settings.extraQueryParams).toBeUndefined();
		expect(settings.extraTokenParams).toBeUndefined();
	});

	it('signOut() calls signoutRedirect(), whose endpoint discovery names', async () => {
		vi.stubGlobal('window', { sessionStorage: {} as Storage });
		vi.stubGlobal('location', {
			origin: 'https://app.example',
			href: 'https://app.example/'
		});
		vi.stubGlobal('history', { replaceState: vi.fn() });

		hoisted.next.getUser.mockResolvedValueOnce({
			expired: false,
			access_token: 'tok',
			profile: { name: 'Lena', email: 'lena@acme.example' }
		});
		hoisted.next.signoutRedirect.mockResolvedValueOnce(undefined);

		const config = resolveConfig(
			{
				authMode: 'oidc',
				oidcAuthority: 'https://idp.example',
				oidcClientId: 'cid_1',
				oidcAudience: 'aud'
			},
			{}
		);
		const auth = await startAuth(config);
		expect(auth).not.toBeNull();

		const settings = hoisted.instances[0].settings as { post_logout_redirect_uri: string };
		expect(settings.post_logout_redirect_uri).toBe('https://app.example/');

		await auth!.signOut();
		expect(hoisted.next.signoutRedirect).toHaveBeenCalledTimes(1);
	});
});
