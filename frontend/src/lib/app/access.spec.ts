import { describe, expect, it } from 'vitest';
import {
	can,
	canOn,
	canManageWorkspace,
	chooseWorkspace,
	invitationIn,
	isCompatibleServer,
	safeLogoutUrl,
	safePath,
	withTenant
} from './access';
import { resolveConfig } from './config';
import type { Me } from '#lib/api/types.js';

describe('the workspace in API paths (13, 0.3)', () => {
	it('goes after the area for runtime, onboarding and live', () => {
		expect(withTenant('/api/runtime/workflows', 'org_abc', false)).toBe(
			'/api/runtime/org_abc/workflows'
		);
		expect(withTenant('/api/onboarding/setup', 'org_abc', false)).toBe(
			'/api/onboarding/org_abc/setup'
		);
		expect(withTenant('/api/live/stream', 'org_abc', false)).toBe('/api/live/org_abc/stream');
	});
	it('is left out for a single-tenant server, without a tenant, and for anything that is not a tenant id', () => {
		expect(withTenant('/api/runtime/workflows', 'org_abc', true)).toBe('/api/runtime/workflows');
		expect(withTenant('/api/runtime/workflows', null, false)).toBe('/api/runtime/workflows');
		expect(withTenant('/api/runtime/workflows', '../admin', false)).toBe('/api/runtime/workflows');
		expect(withTenant('/health', 'org_abc', false)).toBe('/health');
	});
});

describe('choosing a workspace (13, 0.4)', () => {
	const t = (id: string) => ({ id, role: 'owner' });
	it('opens the only one, asks among several, and says when there is none', () => {
		expect(chooseWorkspace([t('a')], null)).toEqual({ kind: 'open', id: 'a' });
		expect(chooseWorkspace([t('a'), t('b')], null)).toMatchObject({ kind: 'pick' });
		expect(chooseWorkspace([], null)).toEqual({ kind: 'none' });
	});
	it('reopens the one chosen before, if it is still allowed', () => {
		expect(chooseWorkspace([t('a'), t('b')], 'b')).toEqual({ kind: 'open', id: 'b' });
		expect(chooseWorkspace([t('a'), t('b')], 'gone')).toMatchObject({ kind: 'pick' });
	});
});

describe('permissions (13, 0.5)', () => {
	it('hide nothing when the server reports none', () => {
		expect(can(null, 'workflow:create')).toBe(true);
		expect(can({ permissions: {} }, 'workflow:execute')).toBe(true);
	});
	it('show only what is granted', () => {
		const viewer = { permissions: { 'workflow:read': 'allow' as const } };
		expect(can(viewer, 'workflow:read')).toBe(true);
		expect(can(viewer, 'workflow:create')).toBe(false);
	});
	it('keep user management hidden unless granted explicitly', () => {
		expect(can(null, 'user_management:access')).toBe(false);
		expect(can({ permissions: {} }, 'user_management:access')).toBe(false);
		expect(
			can({ permissions: { 'user_management:access': 'allow' } }, 'user_management:access')
		).toBe(true);
	});
	it('allows workspace management when permission enforcement is off, for unscoped local/trust_proxy owners, and enforces permissions otherwise', () => {
		expect(canManageWorkspace(null)).toBe(true);
		expect(canManageWorkspace({ permissions: {}, role: null })).toBe(true);
		expect(canManageWorkspace({ permissions: { 'workflow:read': 'allow' }, role: 'viewer' })).toBe(
			false
		);
		expect(
			canManageWorkspace({
				permissions: { 'workflow:read': 'allow' },
				role: 'admin',
				auth_provider: 'oidc'
			})
		).toBe(false);
		expect(
			canManageWorkspace({
				permissions: { 'workflow:read': 'allow' },
				role: 'owner',
				scope: 'read_only',
				auth_provider: 'local'
			})
		).toBe(false);
		expect(
			canManageWorkspace({
				permissions: { 'workflow:read': 'allow' },
				role: 'admin',
				scope: 'restricted',
				auth_provider: 'trust_proxy'
			})
		).toBe(false);
		expect(
			canManageWorkspace({
				permissions: { 'workflow:read': 'allow' },
				role: 'owner',
				scope: 'full',
				auth_provider: 'local'
			})
		).toBe(true);
		expect(
			canManageWorkspace({
				permissions: { 'workflow:read': 'allow' },
				role: 'admin',
				auth_provider: 'trust_proxy'
			})
		).toBe(true);
		expect(
			canManageWorkspace({
				permissions: {},
				role: 'owner',
				scope: 'read_only',
				auth_provider: 'local'
			})
		).toBe(false);
		expect(
			canManageWorkspace({
				permissions: { 'user_management:access': 'allow' },
				role: 'member'
			})
		).toBe(true);
	});
});

describe('safe internal redirect paths (P0-22)', () => {
	it('accepts same-origin relative paths and rejects open redirects', () => {
		expect(safePath('/')).toBe('/');
		expect(safePath('/s/finance?region=dach#top')).toBe('/s/finance?region=dach#top');
		expect(safePath('//evil.com')).toBeNull();
		expect(safePath('/\\evil.com')).toBeNull();
		expect(safePath('https://evil.com')).toBeNull();
		expect(safePath('/foo\nbar')).toBeNull();
		expect(safePath(null)).toBeNull();
		expect(safePath('')).toBeNull();
	});
});

describe('console and server versions (13, 0.7)', () => {
	it('fit within one minor of the same major', () => {
		expect(isCompatibleServer('12.1.0', '12.0.4')).toBe(true);
		expect(isCompatibleServer('12.1.0', '12.3.0')).toBe(false);
		expect(isCompatibleServer('12.1.0', '13.1.0')).toBe(false);
	});
	it('say nothing for unreleased builds', () => {
		expect(isCompatibleServer('dev', '12.0.0')).toBeNull();
		expect(isCompatibleServer('12.0.0', undefined)).toBeNull();
	});
	it('say nothing for rolling dev builds, on either side', () => {
		expect(isCompatibleServer('12.0.0-dev-57', '14.0.4-dev')).toBeNull();
		// Dev builds as every runtara repository names them: X.Y.Z-dev.<commit12>.
		expect(isCompatibleServer('14.0.4-dev.0a1b2c3d4e5f', '14.0.4')).toBeNull();
		expect(isCompatibleServer('14.0.4', '14.1.0-dev.9f8e7d6c5b4a')).toBeNull();
		expect(isCompatibleServer('14.1.0-dev.3+5a5bb22a788d', '14.0.4')).toBeNull();
		expect(isCompatibleServer('14.0.4', '14.0.4-dev')).toBeNull();
		expect(isCompatibleServer('14.0.4', 'dev-14.0.4')).toBeNull();
	});
	it('compare a release candidate as its release', () => {
		expect(isCompatibleServer('14.1.0-rc.1', '14.0.4')).toBe(true);
		expect(isCompatibleServer('14.1.0+build.7', '12.0.0')).toBe(false);
	});
});

describe('configuration (13, 0.1)', () => {
	it('prefers the deployment over the build, and defaults to sign-in through the IdP', () => {
		const c = resolveConfig(
			{ oidcClientId: 'deployed' },
			{ VITE_OIDC_CLIENT_ID: 'built', VITE_RUNTARA_VERSION: '12.0.0' }
		);
		expect(c.oidc.clientId).toBe('deployed');
		expect(c.authMode).toBe('oidc');
		expect(c.version).toBe('12.0.0');
	});

	it('reads the invitation an address carries, and nothing else', () => {
		expect(invitationIn('https://app.example/invitations/accept?tenant=acme&token=abc')).toEqual({
			tenant: 'acme',
			token: 'abc'
		});
		expect(
			invitationIn('https://app.example/invitations/accept/?tenant=acme&token=abc')
		).not.toBeNull();
		expect(invitationIn('https://app.example/invitations/accept?tenant=acme')).toBeNull();
		expect(invitationIn('https://app.example/invitations/accept?tenant=a/b&token=x')).toBeNull();
		expect(invitationIn('https://app.example/settings?tenant=acme&token=abc')).toBeNull();
	});

	it('validates proxy logoutUrl against unsafe schemes and protocol-relative redirects', () => {
		expect(safeLogoutUrl('/?gcp-iap-mode=CLEAR_LOGIN_COOKIE')).toBe(
			'/?gcp-iap-mode=CLEAR_LOGIN_COOKIE'
		);
		expect(safeLogoutUrl('/cdn-cgi/access/logout')).toBe('/cdn-cgi/access/logout');
		expect(safeLogoutUrl('https://team.cloudflareaccess.com/cdn-cgi/access/logout')).toBe(
			'https://team.cloudflareaccess.com/cdn-cgi/access/logout'
		);
		expect(safeLogoutUrl('javascript:alert(1)')).toBeNull();
		expect(safeLogoutUrl('data:text/html,x')).toBeNull();
		expect(safeLogoutUrl('//evil.example/logout')).toBeNull();
		expect(safeLogoutUrl('/logout\r\n')).toBeNull();
		expect(safeLogoutUrl('   ')).toBeNull();
		expect(safeLogoutUrl(null)).toBeNull();

		const c = resolveConfig(
			{ authMode: 'trust_proxy', logoutUrl: '/cdn-cgi/access/logout' },
			{ VITE_RUNTARA_LOGOUT_URL: '/ignored' }
		);
		expect(c.logoutUrl).toBe('/cdn-cgi/access/logout');
	});
});

describe('canOn', () => {
	const member = {
		user_id: 'u_marcus',
		permissions: { 'workflow:delete': 'own', 'workflow:update': 'allow' } as Me['permissions']
	};
	it('grants "allow" on anything, and "own" only on what the person owns', () => {
		expect(canOn(member, 'workflow:update', 'u_elena')).toBe(true);
		expect(canOn(member, 'workflow:delete', 'u_marcus')).toBe(true);
		expect(canOn(member, 'workflow:delete', 'u_elena')).toBe(false);
		expect(canOn(member, 'workflow:delete', null)).toBe(false);
		expect(canOn(member, 'trigger:delete', 'u_marcus')).toBe(false);
	});
	it('is open when permissions are not enforced', () => {
		expect(canOn({ user_id: null, permissions: {} }, 'workflow:delete', 'x')).toBe(true);
	});
});
