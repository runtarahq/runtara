// Access rules (13, Part 0): the tenant in API paths, which workspace to open,
// and whether this console fits the server. Pure, so they are tested directly.
import type { Me, Permission } from '#lib/api/types.js';

/** Areas whose paths carry the tenant: /api/runtime/{tenant}/… */
const TENANT_AREAS = /^\/api\/(runtime|onboarding|live)\//;
/** A tenant as a path may carry it; anything else names no tenant. */
const TENANT_SEGMENT = /^[A-Za-z0-9_-]{1,128}$/;

export function withTenant(path: string, tenant: string | null, strip: boolean): string {
	if (strip || !tenant || !TENANT_SEGMENT.test(tenant)) return path;
	return path.replace(TENANT_AREAS, (m) => `${m}${encodeURIComponent(tenant)}/`);
}

/** The invitation a page's address carries (`/invitations/accept?tenant=…&token=…`), if any. */
export function invitationIn(href: string): { tenant: string; token: string } | null {
	const u = new URL(href, 'https://runtara.invalid');
	if (u.pathname.replace(/\/+$/, '') !== '/invitations/accept') return null;
	const tenant = u.searchParams.get('tenant');
	const token = u.searchParams.get('token');
	return tenant && token && TENANT_SEGMENT.test(tenant) ? { tenant, token } : null;
}

export type WorkspaceChoice =
	| { kind: 'open'; id: string }
	| { kind: 'pick'; tenants: { id: string; role: string | null }[] }
	| { kind: 'none' };

/** One workspace: open it. Several: the person picks (a remembered choice wins if still allowed). None: no access. */
export function chooseWorkspace(
	tenants: { id: string; role: string | null }[],
	remembered: string | null
): WorkspaceChoice {
	if (remembered && tenants.some((t) => t.id === remembered))
		return { kind: 'open', id: remembered };
	if (tenants.length === 1) return { kind: 'open', id: tenants[0].id };
	if (tenants.length > 1) return { kind: 'pick', tenants };
	return { kind: 'none' };
}

/**
 * Validates an internal redirect path against open-redirect payloads
 * (rejects protocol-relative `//evil.com`, backslashes, control chars, or external origins).
 */
export function safePath(value: string | null | undefined): string | null {
	if (!value || !value.startsWith('/') || value.startsWith('//') || value.includes('\\')) {
		return null;
	}
	for (let i = 0; i < value.length; i++) {
		const code = value.charCodeAt(i);
		if (code < 0x20 || code === 0x7f) return null;
	}
	try {
		const u = new URL(value, 'https://runtara.invalid');
		return u.origin === 'https://runtara.invalid' ? value : null;
	} catch {
		return null;
	}
}

/**
 * Validates an optional proxy sign-out URL (`RUNTARA_UI_LOGOUT_URL`): allows either a
 * safe same-origin relative path (e.g. `/?gcp-iap-mode=CLEAR_LOGIN_COOKIE`,
 * `/cdn-cgi/access/logout`) or an explicit `http(s)://` URL, rejecting `javascript:`,
 * `data:`, protocol-relative `//…`, and control characters.
 */
export function safeLogoutUrl(value: string | null | undefined): string | null {
	if (!value) return null;
	for (let i = 0; i < value.length; i++) {
		const code = value.charCodeAt(i);
		if (code < 0x20 || code === 0x7f) return null;
	}
	const trimmed = value.trim();
	if (!trimmed) return null;
	if (trimmed.startsWith('/')) return safePath(trimmed);
	try {
		const u = new URL(trimmed);
		return u.protocol === 'https:' || u.protocol === 'http:' ? trimmed : null;
	} catch {
		return null;
	}
}

/**
 * True when the caller may do it. An empty permission map (enforcement off,
 * local modes, or /me not loaded yet) hides nothing; the server still enforces.
 * `user_management:access` is default-deny: only an explicit grant shows it.
 */
export function can(me: Pick<Me, 'permissions'> | null, permission: Permission): boolean {
	const perms = me?.permissions ?? {};
	if (permission === 'user_management:access') return permission in perms;
	if (Object.keys(perms).length === 0) return true;
	return permission in perms;
}

/**
 * May do `permission` to something `ownerId` owns: granted outright ("allow"), or only on one's
 * own ("own", as a member may delete only the workflows they made).
 */
export function canOn(
	me: Pick<Me, 'permissions' | 'user_id'> | null,
	permission: Permission,
	ownerId: string | null | undefined
): boolean {
	const perms = me?.permissions ?? {};
	if (Object.keys(perms).length === 0) return true;
	const grant = perms[permission];
	if (grant === 'allow') return true;
	return grant === 'own' && !!ownerId && ownerId === me?.user_id;
}

/**
 * May change the workspace, its people and keys (Settings):
 * when permission enforcement is off (`permissions === {}` and `role === null`, or `/me` not loaded),
 * returns `true` (fail-open for UI clarity; server enforces). Otherwise requires an explicit
 * `user_management:access` grant — except for unscoped (`!scope || scope === 'full'`)
 * interactive `local` / `trust_proxy` owners and admins (where `/me` omits
 * `user_management:access` because there is no IdP to invite people with).
 */
export function canManageWorkspace(
	me: Partial<Pick<Me, 'permissions' | 'role' | 'scope' | 'auth_provider'>> | null
): boolean {
	if (!me) return true;
	if (can(me as Pick<Me, 'permissions'>, 'user_management:access')) return true;
	const isUnscoped = !me.scope || me.scope === 'full';
	if (!isUnscoped) return false;
	const perms = me.permissions ?? {};
	if (Object.keys(perms).length === 0) {
		return (me.role ?? null) === null || ['owner', 'admin'].includes(me.role ?? '');
	}
	const isSelfHosted = me.auth_provider === 'local' || me.auth_provider === 'trust_proxy';
	return isSelfHosted && ['owner', 'admin'].includes(me.role ?? '');
}

/** A release's major and minor; null for anything else: "dev", or a dev build's X.Y.Z-dev... */
function parse(v: string | undefined | null) {
	const m = /^v?(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$/.exec(v?.trim() ?? '');
	if (!m || /^-dev([.-]|$)/.test(m[4] ?? '')) return null;
	return { major: Number(m[1]), minor: Number(m[2]) };
}

/**
 * Same major, minors at most one apart. null when either is not a release:
 * "dev", or a rolling dev build (X.Y.Z-dev, X.Y.Z-dev-N, X.Y.Z-dev.N+commit),
 * whose number names the release it follows, not what it serves.
 */
export function isCompatibleServer(
	console: string | null | undefined,
	server: string | null | undefined
): boolean | null {
	const a = parse(console);
	const b = parse(server);
	if (!a || !b) return null;
	return a.major === b.major && Math.abs(a.minor - b.minor) <= 1;
}
