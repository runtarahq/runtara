// Runtime configuration (13, 0.1): window.__RUNTARA_CONFIG__ from a deployment's
// config.js, else build-time VITE_* values.
import { safeLogoutUrl } from './access';

export type AuthMode = 'oidc' | 'local' | 'trust_proxy';

export interface RuntimeConfig {
	authMode?: string;
	oidcAuthority?: string;
	oidcClientId?: string;
	oidcAudience?: string;
	logoutUrl?: string;
	apiBaseUrl?: string;
	blobPreviewOrigin?: string;
	tenantId?: string;
	stripOrgId?: string;
	version?: string;
	headless?: string;
}

declare global {
	interface Window {
		__RUNTARA_CONFIG__?: RuntimeConfig;
	}
}

const clean = (v: string | undefined) => (v?.trim() ? v.trim() : undefined);

export function resolveConfig(runtime: RuntimeConfig, env: Record<string, string | undefined>) {
	const pick = (r: string | undefined, e: string | undefined) => clean(r) ?? clean(e);
	const mode = pick(runtime.authMode, env.VITE_RUNTARA_AUTH_MODE);
	const authMode: AuthMode =
		mode === 'local'
			? 'local'
			: mode === 'trust_proxy' || mode === 'trust-proxy'
				? 'trust_proxy'
				: 'oidc';
	return {
		authMode,
		oidc: {
			authority: pick(runtime.oidcAuthority, env.VITE_OIDC_AUTHORITY)?.replace(/\/+$/, ''),
			clientId: pick(runtime.oidcClientId, env.VITE_OIDC_CLIENT_ID),
			audience: pick(runtime.oidcAudience, env.VITE_OIDC_AUDIENCE)
		},
		logoutUrl: safeLogoutUrl(pick(runtime.logoutUrl, env.VITE_RUNTARA_LOGOUT_URL)),
		apiBaseUrl: (pick(runtime.apiBaseUrl, env.VITE_API_BASE) ?? '').replace(/\/$/, ''),
		blobPreviewOrigin:
			pick(runtime.blobPreviewOrigin, env.VITE_BLOB_PREVIEW_ORIGIN)?.replace(/\/+$/, '') ?? null,
		tenantId: pick(runtime.tenantId, env.VITE_RUNTARA_TENANT_ID) ?? null,
		stripOrgId: pick(runtime.stripOrgId, env.VITE_STRIP_ORG_ID) === 'true',
		version: pick(runtime.version, env.VITE_RUNTARA_VERSION) ?? 'dev',
		headless: pick(runtime.headless, env.VITE_RUNTARA_HEADLESS) === 'true'
	};
}

export type ConsoleConfig = ReturnType<typeof resolveConfig>;
