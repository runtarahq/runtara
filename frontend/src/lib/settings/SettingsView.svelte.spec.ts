import { userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core, management, onboarding } from '#lib/api/client.js';
import { app } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import SettingsView from './SettingsView.svelte';

const { mockGoto, mockBeforeNavigateCallbacks } = vi.hoisted(() => ({
	mockGoto: vi.fn<(...args: unknown[]) => Promise<void>>(),
	mockBeforeNavigateCallbacks: [] as Array<(nav: unknown) => void>
}));

vi.mock('$app/navigation', () => ({
	goto: (...args: unknown[]) => mockGoto(...args),
	beforeNavigate: (cb: (nav: unknown) => void) => {
		mockBeforeNavigateCallbacks.push(cb);
	}
}));

describe('SettingsView (M3.2)', () => {
	beforeEach(() => {
		vi.restoreAllMocks();
		mockGoto.mockReset().mockResolvedValue(undefined);
		mockBeforeNavigateCallbacks.length = 0;
		session.me = {
			org_id: 't1',
			user_id: 'u1',
			email: 'owner@acme.example',
			name: 'Owner',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		app.workspace = {
			tenantId: 't1',
			name: 'Acme',
			description: 'Outdoor gear.',
			topSpaceId: 'sp_top',
			timeZone: 'Europe/Berlin',
			host: 'https://acme.runtara.com',
			me: { id: 'u1', name: 'Owner', initials: 'OW', teamIds: [] }
		};
		vi.spyOn(management, 'people').mockResolvedValue({ members: [], invitations: [] });
		vi.spyOn(management, 'apiKeys').mockResolvedValue([
			{
				id: 'k1',
				org_id: 't1',
				name: 'Shop backend',
				key_prefix: 'rt_k1',
				last_used_at: null,
				created_at: '2026-11-26T00:00:00Z',
				is_revoked: false
			}
		]);
		vi.spyOn(onboarding, 'aiTool').mockResolvedValue({
			data: {
				tool: 'claude',
				status: 'connected',
				mcpAddress: 'https://acme.runtara.com/mcp',
				connectedAt: '2026-11-26T00:00:00Z'
			},
			cursor: '1'
		});
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: { spaces: [], dimensions: [] },
			cursor: '1'
		});
		vi.spyOn(core, 'getTenantBlobConfig').mockResolvedValue({
			storageMode: 'platform_scratch',
			connectionId: null,
			bucket: null,
			prefix: null,
			ttlPolicy: 'retain'
		});
		vi.spyOn(core, 'connections').mockResolvedValue({
			data: {
				content: [],
				number: 0,
				size: 200,
				totalElements: 0,
				totalPages: 0,
				first: true,
				last: true,
				numberOfElements: 0
			},
			cursor: '1'
		});
	});

	it('uses page-heading, links to /welcome?page=7, and does not wipe cleared Name (P0-16)', async () => {
		const screen = await render(SettingsView);
		const heading = screen.getByRole('heading', { name: 'Settings' });
		expect(heading.element().classList.contains('page-heading')).toBe(true);

		const nameInput = screen.getByTestId('workspace-name');
		await nameInput.fill('');
		await expect.element(nameInput).toHaveValue('');
		await expect.element(screen.getByTestId('save-workspace')).toBeDisabled();

		const aiLink = screen.getByRole('link', { name: 'Connect another' });
		await expect.element(aiLink).toHaveAttribute('href', '/welcome?page=7&back=/settings');
	});

	it('saves Workspace.description and reloads spaces', async () => {
		const spy = vi.spyOn(core, 'updateWorkspace').mockResolvedValue({
			data: { ...app.workspace!, description: 'Updated description.' },
			cursor: '2'
		});
		const screen = await render(SettingsView);

		const desc = screen.getByTestId('workspace-description');
		await desc.fill('Updated description.');
		await expect.element(screen.getByTestId('save-workspace')).toBeEnabled();
		await screen.getByTestId('save-workspace').click();

		expect(spy).toHaveBeenCalledWith({
			name: 'Acme',
			description: 'Updated description.',
			timeZone: 'Europe/Berlin'
		});
		expect(core.spaces).toHaveBeenCalled();
	});

	it('resets revoking state on Escape so the Revoke dialog can reopen (P0-15)', async () => {
		const screen = await render(SettingsView);
		const revokeBtn = screen.getByTestId('revoke-key');
		await revokeBtn.click();

		const dlg = screen.container.querySelector('dialog')!;
		expect(dlg.open).toBe(true);

		await userEvent.keyboard('{Escape}');
		await expect.poll(() => dlg.open).toBe(false);

		await revokeBtn.click();
		await expect.poll(() => dlg.open).toBe(true);
		await screen.unmount();
	});

	it('gates workspace edits for viewer role while keeping personal API key actions available', async () => {
		session.me = {
			...session.me!,
			role: 'viewer',
			permissions: { 'workflow:read': 'allow' }
		};

		const screen = await render(SettingsView);
		await expect
			.element(screen.getByText('Acme · You can see these settings but not change them.'))
			.toBeVisible();
		await expect.element(screen.getByTestId('workspace-name')).toBeDisabled();
		await expect.element(screen.getByTestId('workspace-description')).toBeDisabled();
		await expect.element(screen.getByTestId('time-zone')).toBeDisabled();
		await expect.element(screen.getByTestId('save-workspace')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('revoke-key')).toBeVisible();
		await expect.element(screen.getByTestId('key-name')).toBeVisible();
		await expect.element(screen.getByTestId('make-key')).toBeVisible();
		await expect.element(screen.getByTestId('open-team')).toHaveTextContent('See your team');
		await screen.unmount();
	});

	it('creates an API key inline with Copy "Copied" feedback and Done, and revokes via confirmation Dialog', async () => {
		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: { writeText }
		});
		const createSpy = vi.spyOn(management, 'createApiKey').mockResolvedValue({
			id: 'k2',
			org_id: 't1',
			name: 'CI Runner',
			key_prefix: 'rt_k2',
			last_used_at: null,
			created_at: '2026-11-27T00:00:00Z',
			is_revoked: false,
			key: 'rt_secret_12345'
		});
		const revokeSpy = vi.spyOn(management, 'revokeApiKey').mockResolvedValue(undefined);
		const keysSpy = vi
			.spyOn(management, 'apiKeys')
			.mockResolvedValueOnce([
				{
					id: 'k1',
					org_id: 't1',
					name: 'Shop backend',
					key_prefix: 'rt_k1',
					last_used_at: null,
					created_at: '2026-11-26T00:00:00Z',
					is_revoked: false
				}
			])
			.mockResolvedValueOnce([
				{
					id: 'k1',
					org_id: 't1',
					name: 'Shop backend',
					key_prefix: 'rt_k1',
					last_used_at: null,
					created_at: '2026-11-26T00:00:00Z',
					is_revoked: false
				},
				{
					id: 'k2',
					org_id: 't1',
					name: 'CI Runner',
					key_prefix: 'rt_k2',
					last_used_at: null,
					created_at: '2026-11-27T00:00:00Z',
					is_revoked: false
				}
			])
			.mockResolvedValueOnce([
				{
					id: 'k2',
					org_id: 't1',
					name: 'CI Runner',
					key_prefix: 'rt_k2',
					last_used_at: null,
					created_at: '2026-11-27T00:00:00Z',
					is_revoked: false
				}
			]);

		const screen = await render(SettingsView);
		const makeBtn = screen.getByTestId('make-key');
		await expect.element(makeBtn).toBeDisabled();

		await screen.getByTestId('key-name').fill('  CI Runner  ');
		await expect.element(makeBtn).toBeEnabled();
		await makeBtn.click();

		expect(createSpy).toHaveBeenCalledWith('CI Runner');
		await expect.element(screen.getByTestId('new-key-value')).toHaveTextContent('rt_secret_12345');

		const copyBtn = screen.getByTestId('new-key').getByRole('button', { name: 'Copy' });
		await copyBtn.click();
		expect(writeText).toHaveBeenCalledWith('rt_secret_12345');
		await expect
			.element(screen.getByTestId('new-key').getByRole('button', { name: 'Copied' }))
			.toBeVisible();

		await screen.getByRole('button', { name: 'Done' }).click();
		await expect.element(screen.getByTestId('new-key')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('key-name')).toBeVisible();

		// Confirm Revoke API key
		await screen.getByTestId('revoke-key').first().click();
		await expect
			.element(screen.getByTestId('confirm-text'))
			.toMatchTextContent(/Anything using it stops working at once\./);
		await screen.getByTestId('confirm').click();
		await expect.poll(() => revokeSpy.mock.calls.length).toBe(1);
		expect(revokeSpy).toHaveBeenCalledWith('k1');
		await expect.poll(() => keysSpy.mock.calls.length).toBe(3);
		await expect.element(screen.getByText('Shop backend')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('displays wsError, keyError, and LoadError retry for people and API keys', async () => {
		vi.spyOn(core, 'updateWorkspace').mockRejectedValueOnce(
			new ApiRequestError(400, 'BAD_NAME', 'Name is reserved.')
		);
		vi.spyOn(management, 'createApiKey').mockRejectedValueOnce(new Error('Key limit reached'));
		const peopleSpy = vi
			.spyOn(management, 'people')
			.mockRejectedValueOnce(new Error('People fail'))
			.mockResolvedValueOnce({
				members: [
					{
						id: 'u1',
						name: 'Owner',
						email: 'owner@acme.example',
						role: 'owner',
						joinedAt: '2026-11-26T00:00:00Z',
						you: true
					}
				],
				invitations: []
			});
		const keysSpy = vi
			.spyOn(management, 'apiKeys')
			.mockRejectedValueOnce(new Error('Keys fail'))
			.mockResolvedValueOnce([]);

		const screen = await render(SettingsView);
		await expect
			.element(screen.getByText('The people in this workspace could not be loaded right now.'))
			.toBeVisible();
		await expect.element(screen.getByText('API keys could not be loaded right now.')).toBeVisible();

		// Retry both LoadErrors
		const retryBtns = screen.getByRole('button', { name: 'Try again' });
		await retryBtns.nth(0).click();
		await retryBtns.nth(0).click();
		await expect.poll(() => peopleSpy.mock.calls.length).toBe(2);
		await expect.poll(() => keysSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByText('1 member')).toBeVisible();
		await expect.element(screen.getByText('No keys yet.')).toBeVisible();

		// Workspace save error alert
		await screen.getByTestId('workspace-name').fill('Acme Corp');
		await screen.getByTestId('save-workspace').click();
		await expect.element(screen.getByRole('alert')).toHaveTextContent('Name is reserved.');

		// API key create error alert
		await screen.getByTestId('key-name').fill('Broken key');
		await screen.getByTestId('make-key').click();
		await expect
			.element(screen.getByTestId('settings-keys').getByRole('alert'))
			.toHaveTextContent('The key could not be made.');
		await screen.unmount();
	});

	it('shows local sign-in mode summary instead of 0 members in Settings (SYN-966, SYN-988)', async () => {
		session.me = { ...session.me!, user_id: 'local', name: 'Local User' };
		vi.spyOn(management, 'people').mockResolvedValue({ members: [], invitations: [] });
		vi.spyOn(management, 'apiKeys').mockResolvedValue([]);

		const screen = await render(SettingsView);
		await expect
			.element(screen.getByTestId('settings-people'))
			.toMatchTextContent(/Local sign-in mode · 1 local user/);
		await screen.unmount();
	});

	it('keeps blob storage clean on fresh platform_scratch load and guards beforeNavigate when blobChanged is true (R2-3)', async () => {
		const screen = await render(SettingsView);
		await expect.element(screen.getByTestId('save-blob-storage')).toBeDisabled();

		// Unmodified load: beforeNavigate does not cancel navigation.
		const cleanCancel = vi.fn();
		const targetUrl = new URL('/activity', window.location.origin);
		for (const cb of mockBeforeNavigateCallbacks) {
			cb({ cancel: cleanCancel, to: { url: targetUrl }, type: 'link' });
		}
		expect(cleanCancel).not.toHaveBeenCalled();

		// Modify blob storage -> save button enables and beforeNavigate blocks with leave prompt.
		await screen.getByTestId('blob-storage-mode').selectOptions('byo_connection');
		await screen.getByTestId('blob-storage-connection').fill('conn_1');
		await screen.getByTestId('blob-storage-bucket').fill('my-bucket');
		await expect.element(screen.getByTestId('save-blob-storage')).toBeEnabled();

		const dirtyCancel = vi.fn();
		for (const cb of mockBeforeNavigateCallbacks) {
			cb({ cancel: dirtyCancel, to: { url: targetUrl }, type: 'link' });
		}
		expect(dirtyCancel).toHaveBeenCalledTimes(1);
		await expect
			.element(screen.getByTestId('unsaved-settings'))
			.toHaveTextContent('Your changes to file storage are not saved yet.');

		await screen.getByTestId('leave-unsaved').click();
		expect(mockGoto).toHaveBeenCalledWith(targetUrl);
		await screen.unmount();
	});
});
