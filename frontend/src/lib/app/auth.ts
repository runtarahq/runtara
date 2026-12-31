// Signing in (13, 0.2). In `oidc` mode people sign in on the identity provider's
// own pages, whichever OIDC provider it is (its endpoints come from discovery);
// the console only redirects, handles the callback and attaches the access token.
// The token says who someone is; which workspaces they belong to is the server's
// to say (/me/tenants). Other modes have no sign-in at all.
import { UserManager, WebStorageStateStore, type User } from 'oidc-client-ts';
import { safePath } from './access';
import type { ConsoleConfig } from './config';

export interface Auth {
	readonly mode: ConsoleConfig['authMode'];
	/** Whether sign-out is available (OIDC IdP logout or a configured proxy `logoutUrl`). */
	readonly canSignOut: boolean;
	/** The signed-in person, if any. */
	user(): { name: string | null; email: string | null } | null;
	token(): Promise<string | null>;
	recoverUnauthorized(): Promise<boolean>;
	signOut(): Promise<void>;
}

const PROXY_RELOAD_KEY = 'runtara.proxyReloadAt';
const PROXY_RELOAD_COOLDOWN_MS = 10_000;

const none = (mode: ConsoleConfig['authMode']): Auth => ({
	mode,
	canSignOut: false,
	user: () => null,
	token: () => Promise.resolve(null),
	recoverUnauthorized: () => Promise.resolve(false),
	signOut: () => Promise.resolve()
});

/**
 * Upstream auth proxy (e.g. GCP IAP, Cloudflare Access): no browser-side OIDC flow,
 * cookies authenticate same-origin requests. On 401 (expired proxy session), reload once
 * (with a short sessionStorage cooldown to avoid reload loops if the proxy is misconfigured)
 * so a top-level navigation lets the proxy re-authenticate the browser.
 */
function trustProxy(logoutUrl: string | null): Auth {
	let reloading = false;
	return {
		mode: 'trust_proxy',
		canSignOut: Boolean(logoutUrl),
		user: () => null,
		token: () => Promise.resolve(null),
		recoverUnauthorized: () => {
			if (reloading) return Promise.resolve(false);
			try {
				const last = Number(window.sessionStorage.getItem(PROXY_RELOAD_KEY) ?? '0');
				if (Number.isFinite(last) && last > 0 && Date.now() - last < PROXY_RELOAD_COOLDOWN_MS) {
					return Promise.resolve(false);
				}
				window.sessionStorage.setItem(PROXY_RELOAD_KEY, String(Date.now()));
			} catch {
				// sessionStorage unavailable; still guard once per page load via `reloading`.
			}
			reloading = true;
			location.reload();
			return Promise.resolve(false);
		},
		signOut: () => {
			if (logoutUrl) location.href = logoutUrl;
			return Promise.resolve();
		}
	};
}

export function currentBackPath(href: string): string {
	const u = new URL(href, 'https://runtara.invalid');
	u.searchParams.delete('code');
	u.searchParams.delete('state');
	const qs = u.searchParams.toString();
	return safePath(`${u.pathname}${qs ? `?${qs}` : ''}${u.hash}`) ?? '/';
}

/**
 * Signs in before the app starts. Returns null when the page is being sent to
 * the IdP (nothing else should run).
 */
export async function startAuth(config: ConsoleConfig): Promise<Auth | null> {
	if (config.authMode === 'trust_proxy') return trustProxy(config.logoutUrl);
	if (config.authMode !== 'oidc') return none(config.authMode);
	const rawAuthority = config.oidc.authority;
	const { clientId, audience } = config.oidc;
	const authority = rawAuthority?.replace(/\/+$/, '');
	if (!authority || !clientId)
		throw new Error('Sign-in is not configured: set oidcAuthority and oidcClientId.');

	const returnTo = `${location.origin}/`;
	// An audience is asked for where the provider needs one to issue an API token (Auth0).
	const withAudience = audience ? { audience } : undefined;
	const manager = new UserManager({
		authority,
		client_id: clientId,
		redirect_uri: returnTo,
		// A silent sign-in's frame lands on a page that only hands back the answer: landing on
		// the console would start another console in the frame, which signs in silently again.
		silent_redirect_uri: `${location.origin}/silent-callback.html`,
		post_logout_redirect_uri: returnTo,
		response_type: 'code',
		// offline_access: renewal by refresh token, which works where a third-party
		// cookie (an iframe's silent renew) is blocked.
		scope: 'openid email profile offline_access',
		extraQueryParams: withAudience,
		extraTokenParams: withAudience,
		automaticSilentRenew: true,
		userStore: new WebStorageStateStore({ store: window.sessionStorage })
	});

	const url = new URL(location.href);
	if (url.searchParams.has('error')) {
		const desc =
			url.searchParams.get('error_description') ??
			url.searchParams.get('error') ??
			'Sign-in was cancelled or refused.';
		history.replaceState(null, '', '/');
		throw new Error(desc);
	}
	if (url.searchParams.has('code') && url.searchParams.has('state')) {
		const signedIn = await manager.signinRedirectCallback();
		const back = (signedIn.state as { back?: string } | undefined)?.back;
		history.replaceState(null, '', safePath(back) ?? '/');
	}
	let user: User | null = await manager.getUser();
	if (!user || user.expired) {
		try {
			user = await manager.signinSilent();
		} catch {
			user = null;
		}
	}
	if (!user) {
		await manager.signinRedirect({ state: { back: currentBackPath(location.href) } });
		return null;
	}
	let current: User = user;
	manager.events.addUserLoaded((u) => {
		current = u;
	});

	let silentPromise: Promise<User | null> | null = null;
	let redirectPromise: Promise<void> | null = null;
	let recoverPromise: Promise<boolean> | null = null;

	function silentRenew(): Promise<User | null> {
		if (!silentPromise) {
			silentPromise = manager
				.signinSilent()
				.then((u) => {
					if (u) current = u;
					return u ?? null;
				})
				.catch(() => null)
				.finally(() => {
					silentPromise = null;
				});
		}
		return silentPromise;
	}

	function redirectToSignIn(): Promise<void> {
		if (!redirectPromise) {
			redirectPromise = manager
				.signinRedirect({ state: { back: currentBackPath(location.href) } })
				.catch(() => {
					redirectPromise = null;
				});
		}
		return redirectPromise;
	}

	return {
		mode: 'oidc',
		canSignOut: true,
		user: () => ({
			name: current.profile.name ?? null,
			email: current.profile.email ?? null
		}),
		token: async () => {
			if (current.expired) {
				const refreshed = await silentRenew();
				if (!refreshed || refreshed.expired) return null;
				current = refreshed;
			}
			return current.access_token;
		},
		recoverUnauthorized: () => {
			if (!recoverPromise) {
				recoverPromise = (async () => {
					const refreshed = await silentRenew();
					if (refreshed && !refreshed.expired && refreshed.access_token) {
						current = refreshed;
						return true;
					}
					await manager.removeUser().catch(() => {});
					await redirectToSignIn();
					return false;
				})().finally(() => {
					recoverPromise = null;
				});
			}
			return recoverPromise;
		},
		signOut: () => manager.signoutRedirect()
	};
}
