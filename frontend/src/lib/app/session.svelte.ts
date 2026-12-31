// The session (13, Part 0): server health, which workspace and who the person is.
// Runs before anything loads data.
import { access, ApiRequestError, configureRequests, management } from '#lib/api/client.js';
import type { Me, MyTenants, Permission } from '#lib/api/types.js';
import type { Auth } from './auth';
import {
	can as canWith,
	canOn as canOnWith,
	canManageWorkspace as canManageWorkspaceWith,
	chooseWorkspace,
	invitationIn,
	isCompatibleServer
} from './access';
import type { ConsoleConfig } from './config';
import { limitNotice } from './limits';
import { notify } from './notices.svelte';

export type Phase =
	| 'starting'
	| 'maintenance'
	| 'tenant-not-ready'
	| 'pick'
	| 'no-access'
	| 'lookup-failed'
	| 'invitation-failed'
	| 'auth-failed'
	| 'misconfigured'
	| 'ready';

export const session = $state<{
	phase: Phase;
	me: Me | null;
	tenants: MyTenants['tenants'];
	tenant: string | null;
	serverVersion: string | null;
	/** Why an invitation could not be accepted. */
	invitationError: string | null;
	/** Why OIDC sign-in failed or was cancelled. */
	authError: string | null;
	/** True when lookup-failed came from "Switch workspace" rather than initial boot. */
	picking: boolean;
	/** Where someone who just accepted an invitation starts: the space it said they work in. */
	startSpaceId: string | null;
}>({
	phase: 'starting',
	me: null,
	tenants: [],
	tenant: null,
	serverVersion: null,
	invitationError: null,
	authError: null,
	picking: false,
	startSpaceId: null
});

let auth = $state.raw<Auth | null>(null);
let config = $state.raw<ConsoleConfig | null>(null);
const REMEMBER = 'runtara.workspace';

export function sessionAuth(): Auth | null {
	return auth;
}
export function sessionConfig(): ConsoleConfig | null {
	return config;
}

/** True when the person may do it (13, 0.5): hiding is for clarity, the server enforces. */
export function can(permission: Permission): boolean {
	return canWith(session.me, permission);
}

/** May do `permission` to something `ownerId` owns (a member may delete only their own). */
export function canOn(permission: Permission, ownerId: string | null | undefined): boolean {
	return canOnWith(session.me, permission, ownerId);
}

/**
 * May change the workspace, its people and keys (Settings): an owner or admin by role,
 * anyone granted user management explicitly, or anyone when permission enforcement is off.
 */
export function canManageWorkspace(): boolean {
	return canManageWorkspaceWith(session.me);
}

let maintenanceCleanup: (() => void) | null = null;

function leaveMaintenance() {
	maintenanceCleanup?.();
	maintenanceCleanup = null;
}

function enterMaintenance() {
	if (session.phase === 'maintenance' && maintenanceCleanup) return;
	leaveMaintenance();
	session.phase = 'maintenance';
	const recheck = async () => {
		if (session.phase !== 'maintenance') {
			leaveMaintenance();
			return;
		}
		const h = await access.health().catch(() => ({ status: 0, body: null }));
		if (session.phase !== 'maintenance') {
			leaveMaintenance();
			return;
		}
		if (h.status === 200) {
			leaveMaintenance();
			location.reload();
		}
	};
	const onOnline = () => {
		if (session.phase !== 'maintenance') {
			leaveMaintenance();
			return;
		}
		void recheck();
	};
	const onVisibility = () => {
		if (session.phase !== 'maintenance') {
			leaveMaintenance();
			return;
		}
		if (document.visibilityState === 'visible') void recheck();
	};
	const timer = setInterval(() => void recheck(), 30_000);
	addEventListener('online', onOnline);
	document.addEventListener('visibilitychange', onVisibility);
	maintenanceCleanup = () => {
		clearInterval(timer);
		if (typeof removeEventListener === 'function') removeEventListener('online', onOnline);
		document.removeEventListener?.('visibilitychange', onVisibility);
	};
}

/** Starts the session. Resolves when the workspace is known (phase 'ready') or the person must act. */
export async function startSession(a: Auth, c: ConsoleConfig): Promise<void> {
	auth = a;
	config = c;
	configureRequests({
		...(c.apiBaseUrl ? { base: c.apiBaseUrl } : {}),
		strip: c.stripOrgId,
		token: () => a.token(),
		// GCP IAP returns 401 instead of a CORS-breaking 302 redirect on expired XHR/fetch
		// sessions when requests carry X-Requested-With: XMLHttpRequest.
		extraHeaders: a.mode === 'trust_proxy' ? { 'X-Requested-With': 'XMLHttpRequest' } : undefined,
		onUnavailable: enterMaintenance,
		onTenantNotReady: () => {
			leaveMaintenance();
			session.me = null;
			session.phase = 'tenant-not-ready';
		},
		onUnauthorized: () => a.recoverUnauthorized(),
		// Removed while signed in: forget this workspace and look again at which are left.
		onNotMember: () => {
			if (session.phase !== 'ready') return;
			leaveMaintenance();
			if (c.tenantId || a.mode === 'local') {
				// A console pinned to one workspace (or local mode) has nowhere else to go.
				session.phase = 'no-access';
				return;
			}
			localStorage.removeItem(REMEMBER);
			session.phase = 'starting';
			void resolveWorkspace();
		},
		onLimit: (r) => notify({ tone: 'error', ...limitNotice(r), key: `limit:${r.limit}` })
	});

	const health = await access.health().catch(() => ({ status: 0, body: null }));
	if (health.status === 503) return enterMaintenance();
	if (health.body) {
		session.serverVersion = health.body.version;
		if (isCompatibleServer(c.version, health.body.version) === false) {
			notify({
				tone: 'warning',
				sticky: true,
				key: 'version',
				title: 'This console was not built for this server',
				text: `Console ${c.version}, server ${health.body.version}. Some pages may not work.`
			});
		}
	}
	await resolveWorkspace();
}

/** Which workspace (13, 0.3–0.4). */
export async function resolveWorkspace(): Promise<void> {
	const a = auth!;
	const c = config!;
	leaveMaintenance();
	session.phase = 'starting';
	session.picking = false;
	session.invitationError = null;
	let tenant: string | null = c.tenantId;
	// An invitation link: accept it first, then open the workspace it was to.
	const invitation = a.mode !== 'local' ? invitationIn(location.href) : null;
	if (!invitation && a.mode !== 'local' && location.pathname.endsWith('/invitations/accept')) {
		leaveMaintenance();
		session.invitationError = 'This invitation link is incomplete.';
		session.phase = 'invitation-failed';
		return;
	}
	if (invitation) {
		try {
			const accepted = await management.acceptInvitation(invitation.tenant, invitation.token);
			session.startSpaceId = accepted.spaceId ?? null;
			localStorage.setItem(REMEMBER, invitation.tenant);
			if (!tenant) tenant = invitation.tenant;
			history.replaceState(null, '', '/');
		} catch (err) {
			leaveMaintenance();
			session.invitationError =
				err instanceof ApiRequestError ? err.message : 'The invitation could not be accepted.';
			session.phase = 'invitation-failed';
			return;
		}
	}
	// Which workspaces someone belongs to is the server's to say, not the token's.
	// Applies to both `oidc` and `trust_proxy` (e.g. GCP IAP / Cloudflare Access in front of
	// an `AUTH_PROVIDER=oidc` server); only `local` single-user mode skips membership lookup.
	if (!tenant && a.mode !== 'local') {
		let tenants: MyTenants['tenants'];
		try {
			tenants = (await access.myTenants()).tenants;
		} catch (err) {
			if (
				(err instanceof ApiRequestError && err.code === 'TENANT_NOT_READY') ||
				(session.phase as Phase) === 'tenant-not-ready'
			) {
				leaveMaintenance();
				session.me = null;
				session.phase = 'tenant-not-ready';
				return;
			}
			leaveMaintenance();
			session.phase = 'lookup-failed';
			return;
		}
		session.tenants = tenants;
		const choice = chooseWorkspace(tenants, localStorage.getItem(REMEMBER));
		if (choice.kind === 'none') {
			leaveMaintenance();
			session.phase = 'no-access';
			return;
		}
		if (choice.kind === 'pick') {
			leaveMaintenance();
			session.phase = 'pick';
			return;
		}
		tenant = choice.id;
	}
	await openWorkspace(tenant);
}

async function openWorkspace(tenant: string | null) {
	if (tenant !== session.tenant) {
		session.me = null;
	}
	session.tenant = tenant;
	configureRequests({ tenant });
	try {
		session.me = await access.me();
	} catch (err) {
		if (err instanceof ApiRequestError && err.code === 'NOT_A_MEMBER') {
			leaveMaintenance();
			if (config?.tenantId || auth?.mode === 'local') {
				session.phase = 'no-access';
				return;
			}
			localStorage.removeItem(REMEMBER);
			await resolveWorkspace();
			return;
		}
		if (
			(err instanceof ApiRequestError && err.code === 'TENANT_NOT_READY') ||
			session.phase === 'tenant-not-ready'
		) {
			leaveMaintenance();
			session.me = null;
			session.phase = 'tenant-not-ready';
			return;
		}
		if ((err instanceof ApiRequestError && err.status === 503) || session.phase === 'maintenance') {
			enterMaintenance();
			return;
		}
		leaveMaintenance();
		session.me = null;
		session.phase = 'lookup-failed';
		return;
	}
	if (session.phase !== 'maintenance' && session.phase !== 'tenant-not-ready') {
		leaveMaintenance();
		session.phase = 'ready';
	}
}

/** The person picked a workspace (or switches to another). */
export function pickWorkspace(id: string) {
	localStorage.setItem(REMEMBER, id);
	if (id === session.tenant) {
		leaveMaintenance();
		session.phase = 'ready';
		return;
	}
	// The token is no one workspace's: switching needs no new sign-in.
	location.href = '/';
}

/** Shows the workspace picker again (from the menu). */
export async function chooseAgain() {
	session.picking = true;
	try {
		const tenants = (await access.myTenants()).tenants;
		session.tenants = tenants;
		leaveMaintenance();
		session.phase = tenants.length === 0 ? 'no-access' : 'pick';
	} catch (err) {
		if (
			(err instanceof ApiRequestError && err.code === 'TENANT_NOT_READY') ||
			session.phase === 'tenant-not-ready'
		) {
			leaveMaintenance();
			session.me = null;
			session.phase = 'tenant-not-ready';
			return;
		}
		leaveMaintenance();
		session.phase = 'lookup-failed';
	}
}

export async function signOut() {
	localStorage.removeItem(REMEMBER);
	await auth?.signOut();
}
