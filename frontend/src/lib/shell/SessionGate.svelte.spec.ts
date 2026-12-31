import { page } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { Auth } from '#lib/app/auth.js';
import { session } from '#lib/app/session.svelte.js';
import SessionGate from './SessionGate.svelte';

const mockState = vi.hoisted(() => ({
	auth: null as Auth | null,
	pickWorkspace: vi.fn<(id: string) => void>(),
	signOut: vi.fn<() => Promise<void>>().mockResolvedValue(undefined)
}));

vi.mock('#lib/app/session.svelte.js', async (importOriginal) => {
	const actual = await importOriginal<typeof import('#lib/app/session.svelte.js')>();
	return {
		...actual,
		sessionAuth: () => mockState.auth,
		pickWorkspace: (id: string) => mockState.pickWorkspace(id),
		signOut: () => mockState.signOut()
	};
});

const oidcAuth: Auth = {
	mode: 'oidc',
	canSignOut: true,
	user: () => ({ name: 'Lena', email: 'lena@acme.example' }),
	token: () => Promise.resolve('tok'),
	recoverUnauthorized: () => Promise.resolve(false),
	signOut: () => Promise.resolve()
};

const localAuth: Auth = {
	mode: 'local',
	canSignOut: false,
	user: () => null,
	token: () => Promise.resolve(null),
	recoverUnauthorized: () => Promise.resolve(false),
	signOut: () => Promise.resolve()
};

const trustProxyLogoutAuth: Auth = {
	mode: 'trust_proxy',
	canSignOut: true,
	user: () => null,
	token: () => Promise.resolve(null),
	recoverUnauthorized: () => Promise.resolve(false),
	signOut: () => Promise.resolve()
};

const trustProxyNoLogoutAuth: Auth = {
	mode: 'trust_proxy',
	canSignOut: false,
	user: () => null,
	token: () => Promise.resolve(null),
	recoverUnauthorized: () => Promise.resolve(false),
	signOut: () => Promise.resolve()
};

describe('the session gate (03)', () => {
	beforeEach(() => {
		mockState.auth = null;
		mockState.pickWorkspace.mockReset();
		mockState.signOut.mockReset().mockResolvedValue(undefined);
		session.phase = 'starting';
		session.tenant = null;
		session.tenants = [];
	});

	afterEach(() => {
		mockState.auth = null;
		session.phase = 'starting';
		session.tenant = null;
		session.tenants = [];
	});

	it('offers the workspaces to choose from', async () => {
		session.tenants = [
			{ id: 'org_acme', name: null, role: 'owner' },
			{ id: 'org_beta', name: null, role: 'viewer' }
		];
		session.phase = 'pick';
		await render(SessionGate);
		await expect
			.element(page.getByRole('heading', { name: 'Choose a workspace' }))
			.toBeInTheDocument();
		await expect.element(page.getByText('org_beta')).toBeInTheDocument();
	});

	it('says plainly when there is no workspace, or when the lookup failed', async () => {
		session.phase = 'no-access';
		mockState.auth = oidcAuth;
		const a = await render(SessionGate);
		await expect
			.element(page.getByRole('heading', { name: "You don't have a workspace here." }))
			.toBeInTheDocument();
		await expect.element(page.getByText('Signed in as lena@acme.example.')).toBeVisible();
		await a.unmount();
		mockState.auth = null;
		session.tenant = null;
		session.phase = 'lookup-failed';
		const b = await render(SessionGate);
		await expect.element(page.getByRole('button', { name: 'Try again' })).toBeInTheDocument();
		await expect.element(page.getByTestId('cancel-switch')).not.toBeInTheDocument();
		await b.unmount();
	});

	it('offers Cancel on pick and lookup-failed when switching workspaces (session.tenant is set)', async () => {
		session.tenants = [
			{ id: 'org_acme', name: null, role: 'owner' },
			{ id: 'org_beta', name: null, role: 'viewer' }
		];
		session.tenant = 'org_acme';
		session.phase = 'pick';
		const pickScreen = await render(SessionGate);
		const cancelPick = pickScreen.getByTestId('cancel-switch');
		await expect.element(cancelPick).toBeVisible();
		await cancelPick.click();
		expect(session.phase).toBe('ready');
		await pickScreen.unmount();

		session.phase = 'lookup-failed';
		const failedScreen = await render(SessionGate);
		const cancelFailed = failedScreen.getByTestId('cancel-switch');
		await expect.element(cancelFailed).toBeVisible();
		await cancelFailed.click();
		expect(session.phase).toBe('ready');
		await failedScreen.unmount();
		session.tenant = null;
	});

	it('renders misconfigured and maintenance phases clearly', async () => {
		session.phase = 'misconfigured';
		const miscScreen = await render(SessionGate);
		await expect
			.element(page.getByTestId('session-gate'))
			.toHaveAttribute('data-phase', 'misconfigured');
		await expect
			.element(page.getByRole('heading', { name: 'Sign-in is not set up for this console.' }))
			.toBeInTheDocument();
		await expect
			.element(page.getByText('Whoever runs Runtara here needs to give it the sign-in settings.'))
			.toBeInTheDocument();
		await miscScreen.unmount();

		session.phase = 'maintenance';
		const maintScreen = await render(SessionGate);
		await expect
			.element(page.getByTestId('session-gate'))
			.toHaveAttribute('data-phase', 'maintenance');
		await expect
			.element(page.getByRole('heading', { name: 'Runtara is being updated.' }))
			.toBeInTheDocument();
		await expect
			.element(page.getByText("This page reloads on its own when it's back."))
			.toBeInTheDocument();
		await maintScreen.unmount();
	});

	it('shows Sign out whenever auth.canSignOut is true across pick, no-access, and lookup-failed, and hides it otherwise', async () => {
		session.tenants = [{ id: 'org_acme', name: null, role: 'owner' }];

		for (const authWithLogout of [oidcAuth, trustProxyLogoutAuth]) {
			mockState.auth = authWithLogout;
			for (const phase of ['pick', 'no-access', 'lookup-failed'] as const) {
				session.phase = phase;
				const screen = await render(SessionGate);
				const btn = screen.getByRole('button', { name: 'Sign out' });
				await expect.element(btn).toBeVisible();
				await btn.click();
				await screen.unmount();
			}
		}
		expect(mockState.signOut).toHaveBeenCalledTimes(6);

		for (const withoutLogout of [null, localAuth, trustProxyNoLogoutAuth]) {
			mockState.auth = withoutLogout;
			for (const phase of ['pick', 'no-access', 'lookup-failed'] as const) {
				session.phase = phase;
				const screen = await render(SessionGate);
				await expect
					.element(screen.getByRole('button', { name: 'Sign out' }))
					.not.toBeInTheDocument();
				await screen.unmount();
			}
		}
	});

	it('calls pickWorkspace with the clicked workspace id', async () => {
		session.tenants = [
			{ id: 'org_acme', name: null, role: 'owner' },
			{ id: 'org_beta', name: null, role: 'viewer' }
		];
		session.phase = 'pick';
		const tenantBefore = session.tenant;
		session.tenant = 'org_acme';
		const screen = await render(SessionGate);

		const options = screen.getByTestId('workspace-option');
		await expect.element(options.nth(1)).toBeVisible();
		await expect.element(options.nth(0)).toHaveAttribute('aria-current', 'true');
		expect(options.nth(0).element().textContent).toContain('Owner · current');
		await expect.element(options.nth(1)).not.toHaveAttribute('aria-current');
		await options.nth(1).click();

		expect(mockState.pickWorkspace).toHaveBeenCalledTimes(1);
		expect(mockState.pickWorkspace).toHaveBeenCalledWith('org_beta');
		await screen.unmount();
		session.tenant = tenantBefore;
	});

	it('renders tenant-not-ready phase with Try again, Switch workspace when multiple tenants, and Sign out', async () => {
		mockState.auth = oidcAuth;
		session.tenants = [
			{ id: 'org_acme', name: 'Acme', role: 'owner' },
			{ id: 'org_beta', name: 'Beta', role: 'member' }
		];
		session.phase = 'tenant-not-ready';
		const screen = await render(SessionGate);
		await expect
			.element(page.getByTestId('session-gate'))
			.toHaveAttribute('data-phase', 'tenant-not-ready');
		await expect
			.element(page.getByRole('heading', { name: 'This workspace is still getting ready.' }))
			.toBeInTheDocument();
		await expect.element(screen.getByRole('button', { name: 'Try again' })).toBeVisible();
		await expect.element(screen.getByRole('button', { name: 'Switch workspace' })).toBeVisible();
		await expect.element(screen.getByRole('button', { name: 'Sign out' })).toBeVisible();
		await screen.unmount();
	});
});
