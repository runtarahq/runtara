import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { ApiRequestError, core, management } from '#lib/api/client.js';
import { reloadSpaces } from '#lib/app/app.svelte.js';
import { session } from '#lib/app/session.svelte.js';
import TeamView from './TeamView.svelte';

describe('TeamView (M3.2)', () => {
	beforeEach(async () => {
		vi.restoreAllMocks();
		session.me = {
			org_id: 't1',
			user_id: 'u1',
			email: 'owner@acme.example',
			name: 'Owner',
			role: 'owner',
			scope: 'full',
			permissions: {}
		};
		vi.spyOn(core, 'spaces').mockResolvedValue({
			data: {
				spaces: [
					{
						id: 'sp_top',
						name: 'Acme',
						slug: 'acme',
						parentId: null,
						dimensionId: null,
						path: [],
						icon: null,
						createdAt: '2026-11-27T00:00:00Z'
					},
					{
						id: 'sp_ops',
						name: 'Operations',
						slug: 'operations',
						parentId: 'sp_top',
						dimensionId: 'dim_fn',
						path: [],
						icon: null,
						createdAt: '2026-11-27T00:00:00Z'
					}
				],
				dimensions: [
					{
						id: 'dim_fn',
						key: 'function',
						name: 'Function',
						noun: 'team',
						noneLabel: 'No function',
						position: 0
					}
				]
			},
			cursor: '1'
		});
		await reloadSpaces();
		vi.spyOn(management, 'people').mockResolvedValue({ members: [], invitations: [] });
	});

	it('uses page-heading, "Role" label, helper text, Works in spaceId, and keeps what is worth fixing', async () => {
		const inviteSpy = vi.spyOn(management, 'invite').mockResolvedValue({
			invitations: [
				{
					id: 'inv_1',
					email: 'new@acme.example',
					role: 'member',
					spaceId: 'sp_ops',
					invitedAt: '2026-11-27T00:00:00Z',
					invitedBy: 'Owner',
					expiresAt: '2026-12-04T00:00:00Z'
				}
			],
			skipped: [
				{ email: 'lena@acme.example', reason: 'member' },
				{ email: 'bad-email', reason: 'invalid' }
			]
		});

		const screen = await render(TeamView);
		const heading = screen.getByRole('heading', { name: 'Your team' });
		expect(heading.element().classList.contains('page-heading')).toBe(true);
		await expect
			.element(screen.getByText('Separate them with commas, spaces or new lines.'))
			.toBeVisible();
		await expect.element(screen.getByRole('combobox', { name: 'Role' })).toBeVisible();

		const spaceSelect = screen.getByTestId('invite-space');
		await expect.element(spaceSelect).toHaveValue('');
		await spaceSelect.selectOptions('sp_ops');

		const emails = screen.getByTestId('invite-emails');
		await emails.fill('new@acme.example, lena@acme.example, bad-email');
		await screen.getByTestId('send-invites').click();

		// Not an address is said at once and not sent; one already in is not kept in the box.
		await expect.element(screen.getByTestId('not-emails')).toBeVisible();
		expect(inviteSpy).toHaveBeenCalledWith({
			emails: ['new@acme.example', 'lena@acme.example'],
			role: 'member',
			spaceId: 'sp_ops'
		});
		await expect.element(emails).toHaveValue('bad-email');
		await screen.unmount();
	});

	it('hides invite form and revoke buttons for viewer role while showing lists', async () => {
		session.me = {
			...session.me!,
			role: 'viewer',
			permissions: { 'workflow:read': 'allow' }
		};
		vi.spyOn(management, 'people').mockResolvedValue({
			members: [
				{
					id: 'u1',
					name: 'Owner',
					email: 'owner@acme.example',
					role: 'owner',
					joinedAt: '2026-11-26T00:00:00Z',
					you: false
				}
			],
			invitations: [
				{
					id: 'inv_1',
					email: 'pending@acme.example',
					role: 'member',
					spaceId: 'sp_ops',
					invitedAt: '2026-11-26T00:00:00Z',
					invitedBy: 'Owner',
					expiresAt: '2026-12-03T00:00:00Z'
				}
			]
		});

		const screen = await render(TeamView);
		await expect.element(screen.getByTestId('invitations')).toBeVisible();
		await expect.element(screen.getByText('pending@acme.example')).toBeVisible();
		await expect.element(screen.getByTestId('members')).toBeVisible();
		await expect.element(screen.getByTestId('invite')).not.toBeInTheDocument();
		await expect.element(screen.getByTestId('revoke-invitation')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('updates helper text on invite role selection, revokes invitation directly, and renders LoadError / alert errors', async () => {
		const peopleSpy = vi
			.spyOn(management, 'people')
			.mockRejectedValueOnce(new Error('Failed to load'))
			.mockResolvedValueOnce({
				members: [],
				invitations: [
					{
						id: 'inv_1',
						email: 'pending@acme.example',
						role: 'member',
						spaceId: null,
						invitedAt: '2026-11-26T00:00:00Z',
						invitedBy: 'Owner',
						expiresAt: '2026-12-03T00:00:00Z'
					}
				]
			})
			.mockResolvedValueOnce({ members: [], invitations: [] });
		const revokeSpy = vi.spyOn(management, 'revokeInvitation').mockResolvedValue(undefined);
		const inviteSpy = vi
			.spyOn(management, 'invite')
			.mockRejectedValueOnce(new ApiRequestError(400, 'BAD_INVITE', 'Cannot invite this address.'))
			.mockResolvedValueOnce({ invitations: [], skipped: [] });

		const screen = await render(TeamView);
		await expect
			.element(screen.getByText('Your team could not be loaded right now.'))
			.toBeVisible();

		await screen.getByRole('button', { name: 'Try again' }).click();
		await expect.poll(() => peopleSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByText('pending@acme.example')).toBeVisible();

		// Withdrawing an invitation is confirmed first
		await screen.getByTestId('revoke-invitation').click();
		expect(revokeSpy).not.toHaveBeenCalled();
		await screen.getByTestId('confirm-action').click();
		await expect.poll(() => revokeSpy.mock.calls.length).toBe(1);
		expect(revokeSpy).toHaveBeenCalledWith('inv_1');
		await expect.poll(() => peopleSpy.mock.calls.length).toBe(3);
		await expect.element(screen.getByText('pending@acme.example')).not.toBeInTheDocument();

		// Role select updates helper text and payload role
		const roleSelect = screen.getByTestId('invite-role');
		await roleSelect.selectOptions('viewer');
		await expect.element(screen.getByText('Sees everything, changes nothing.')).toBeVisible();
		await roleSelect.selectOptions('admin');
		await expect.element(screen.getByText('Everything, including people and keys.')).toBeVisible();

		await screen.getByTestId('invite-emails').fill('admin@acme.example');
		await screen.getByTestId('send-invites').click();
		expect(inviteSpy).toHaveBeenCalledWith({
			emails: ['admin@acme.example'],
			role: 'admin',
			spaceId: null
		});
		await expect
			.element(screen.getByRole('alert'))
			.toHaveTextContent('Cannot invite this address.');

		await screen.getByTestId('send-invites').click();
		await expect.poll(() => inviteSpy.mock.calls.length).toBe(2);
		await expect.element(screen.getByRole('alert')).not.toBeInTheDocument();
		await screen.unmount();
	});

	it('an owner changes a role, removes a member, and copies a new invitation link once', async () => {
		const people = {
			members: [
				{
					id: 'u1',
					name: 'Owner',
					email: 'owner@acme.example',
					role: 'owner' as const,
					joinedAt: '2026-11-27T00:00:00Z',
					you: true
				},
				{
					id: 'u2',
					name: 'Bob',
					email: 'bob@acme.example',
					role: 'member' as const,
					joinedAt: '2026-11-27T00:00:00Z',
					you: false
				}
			],
			invitations: []
		};
		vi.spyOn(management, 'people').mockResolvedValue(people);
		const setRole = vi.spyOn(management, 'setRole').mockResolvedValue(undefined);
		const remove = vi
			.spyOn(management, 'removeMember')
			.mockRejectedValueOnce(
				new ApiRequestError(409, 'last_owner', 'A workspace keeps at least one owner.')
			)
			.mockResolvedValue(undefined);
		vi.spyOn(management, 'invite').mockResolvedValue({
			invitations: [
				{
					id: 'inv_9',
					email: 'cy@acme.example',
					role: 'member',
					spaceId: null,
					invitedAt: '2026-11-27T00:00:00Z',
					invitedBy: 'u1',
					expiresAt: '2026-12-04T00:00:00Z',
					link: 'https://app.example/invitations/accept?tenant=t1&token=abc',
					emailed: false
				}
			],
			skipped: []
		});
		const write = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			value: { writeText: write },
			configurable: true
		});

		const apiKeysSpy = vi.spyOn(management, 'apiKeys').mockResolvedValue([]);
		const leave = vi
			.spyOn(management, 'leave')
			.mockRejectedValue(
				new ApiRequestError(409, 'last_owner', 'A workspace keeps at least one owner.')
			);

		const screen = await render(TeamView);
		// Your own role is not a control; Bob's is.
		const roles = screen.getByTestId('member-role');
		await expect.element(roles).toHaveValue('member');
		await roles.selectOptions('viewer');
		expect(setRole).toHaveBeenCalledWith('u2', 'viewer');

		// Leaving is confirmed, and a refusal is said.
		await screen.getByTestId('leave-workspace').click();
		await screen.getByTestId('confirm-action').click();
		await expect.poll(() => leave.mock.calls.length).toBe(1);
		await expect.element(screen.getByText('A workspace keeps at least one owner.')).toBeVisible();

		// Removing someone is confirmed first without calling caller-scoped management.apiKeys().
		await screen.getByTestId('remove-member').click();
		await expect.element(screen.getByText(/loses access at once/)).toBeVisible();
		expect(apiKeysSpy).not.toHaveBeenCalled();
		expect(remove).not.toHaveBeenCalled();
		await screen.getByTestId('confirm-action').click();
		await expect.poll(() => remove.mock.calls.length).toBe(1);
		expect(remove).toHaveBeenLastCalledWith('u2');

		await screen.getByTestId('invite-emails').fill('cy@acme.example');
		await screen.getByTestId('send-invites').click();
		await screen.getByTestId('copy-invite-link').click();
		expect(write).toHaveBeenCalledWith(
			'https://app.example/invitations/accept?tenant=t1&token=abc'
		);
		await expect.element(screen.getByTestId('copy-invite-link')).toHaveTextContent('Copied');
	});

	it('a waiting invitation gets a new link atomically via renewInvitation', async () => {
		const waiting = {
			id: 'inv_old',
			email: 'mia@acme.example',
			role: 'viewer' as const,
			spaceId: 'sp_ops',
			invitedAt: '2026-11-27T00:00:00Z',
			invitedBy: 'u1',
			expiresAt: '2026-12-04T00:00:00Z'
		};
		vi.spyOn(management, 'people').mockResolvedValue({ members: [], invitations: [waiting] });
		const revoke = vi.spyOn(management, 'revokeInvitation');
		const invite = vi.spyOn(management, 'invite');
		const renew = vi.spyOn(management, 'renewInvitation').mockResolvedValue({
			...waiting,
			id: 'inv_new',
			link: 'https://app.example/accept?token=n',
			emailed: false
		});
		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText } });

		const screen = await render(TeamView);
		await screen.getByTestId('new-invite-link').click();
		expect(renew).toHaveBeenCalledWith('inv_old');
		expect(revoke).not.toHaveBeenCalled();
		expect(invite).not.toHaveBeenCalled();
		await screen.getByTestId('copy-new-link').click();
		expect(writeText).toHaveBeenCalledWith('https://app.example/accept?token=n');
		await screen.unmount();
	});

	it("an admin is not offered the owner: no Owner role to give, the owner's row read-only", async () => {
		session.me = { ...session.me!, role: 'admin' };
		vi.spyOn(management, 'people').mockResolvedValue({
			members: [
				{
					id: 'u_owner',
					name: 'Elena',
					email: 'elena@acme.example',
					role: 'owner',
					joinedAt: '2026-11-26T00:00:00Z',
					you: false
				},
				{
					id: 'u_mem',
					name: 'Marcus',
					email: 'marcus@acme.example',
					role: 'member',
					joinedAt: '2026-11-26T00:00:00Z',
					you: false
				}
			],
			invitations: []
		});
		const screen = await render(TeamView);
		await expect.element(screen.getByTestId('member-role')).toBeVisible();
		expect(screen.getByTestId('member-role').elements()).toHaveLength(1);
		expect(screen.getByTestId('remove-member').elements()).toHaveLength(1);
		await expect.element(screen.getByTestId('member-role-text')).toBeVisible();
		const offered = [...screen.getByTestId('invite-role').element().querySelectorAll('option')].map(
			(o) => o.value
		);
		expect(offered).not.toContain('owner');
		await screen.unmount();
	});

	it('explains local sign-in mode when members list is empty for local user (SYN-966, SYN-988)', async () => {
		session.me = { ...session.me!, user_id: 'local', name: 'Local User' };
		vi.spyOn(management, 'people').mockResolvedValue({ members: [], invitations: [] });

		const screen = await render(TeamView);
		await expect
			.element(screen.getByTestId('team-line'))
			.toHaveTextContent('Local sign-in mode · 1 local user');
		await expect
			.element(screen.getByTestId('local-auth-notice'))
			.toMatchTextContent(/Local sign-in mode is active \(Local User\)/);
		await screen.unmount();
	});

	it('shows non-local invitation-disabled guidance when OIDC proxy mode disables invitations', async () => {
		session.me = {
			...session.me!,
			auth_provider: 'oidc',
			invitations_supported: false
		};
		vi.spyOn(management, 'people').mockResolvedValue({
			members: [
				{
					id: 'u1',
					name: 'Lena',
					email: 'lena@acme.example',
					role: 'owner',
					joinedAt: '2026-11-26T00:00:00Z',
					you: true
				}
			],
			invitations: [],
			authMode: 'oidc',
			invitationsSupported: false
		});

		const screen = await render(TeamView);
		await expect
			.element(screen.getByTestId('invite-unavailable'))
			.toMatchTextContent(/OAUTH2_TRUST_JWT_EMAIL=true/);
		expect(screen.getByTestId('invite-unavailable-local').elements()).toHaveLength(0);
		await screen.unmount();
	});

	it('gates "Revoke keys" strictly on mayChange(m), confirms, calls revokeUserKeys, and reports count or error', async () => {
		session.me = {
			...session.me!,
			role: 'admin',
			permissions: { 'user_management:access': 'allow' }
		};
		vi.spyOn(management, 'people').mockResolvedValue({
			members: [
				{
					id: 'u_owner',
					name: 'Elena',
					email: 'elena@acme.example',
					role: 'owner',
					joinedAt: '2026-11-26T00:00:00Z',
					you: false
				},
				{
					id: 'u_self',
					name: 'Admin',
					email: 'admin@acme.example',
					role: 'admin',
					joinedAt: '2026-11-26T00:00:00Z',
					you: true
				},
				{
					id: 'u_mem',
					name: 'Marcus',
					email: 'marcus@acme.example',
					role: 'member',
					joinedAt: '2026-11-26T00:00:00Z',
					you: false
				}
			],
			invitations: []
		});
		const revokeSpy = vi
			.spyOn(management, 'revokeUserKeys')
			.mockResolvedValueOnce({ revoked: 2 })
			.mockResolvedValueOnce({ revoked: 0 })
			.mockRejectedValueOnce(new ApiRequestError(403, 'forbidden', 'Cannot revoke owner keys.'));

		const screen = await render(TeamView);
		const revokeButtons = screen.getByTestId('revoke-user-keys');
		await expect.poll(() => revokeButtons.elements().length).toBe(1);

		// Confirm revoking Marcus's keys (2 revoked)
		await revokeButtons.click();
		await expect
			.element(screen.getByTestId('confirm-text'))
			.toHaveTextContent(
				'All active API keys made by Marcus stop working at once. Their workspace access stays.'
			);
		expect(revokeSpy).not.toHaveBeenCalled();
		await screen.getByTestId('confirm-action').click();
		await expect.poll(() => revokeSpy.mock.calls.length).toBe(1);
		expect(revokeSpy).toHaveBeenCalledWith('u_mem');
		await expect
			.element(screen.getByTestId('member-status'))
			.toHaveTextContent('Revoked 2 active API keys for Marcus.');

		// 0 keys revoked feedback
		await revokeButtons.click();
		await screen.getByTestId('confirm-action').click();
		await expect.poll(() => revokeSpy.mock.calls.length).toBe(2);
		await expect
			.element(screen.getByTestId('member-status'))
			.toHaveTextContent('No active API keys were found for Marcus.');

		// Error feedback
		await revokeButtons.click();
		await screen.getByTestId('confirm-action').click();
		await expect.poll(() => revokeSpy.mock.calls.length).toBe(3);
		await expect
			.element(screen.getByTestId('member-error'))
			.toHaveTextContent('Cannot revoke owner keys.');
		await screen.unmount();
	});

	it('hides "Revoke keys" for non-admin callers', async () => {
		session.me = {
			...session.me!,
			role: 'member',
			permissions: { 'workflow:read': 'allow' }
		};
		vi.spyOn(management, 'people').mockResolvedValue({
			members: [
				{
					id: 'u2',
					name: 'Bob',
					email: 'bob@acme.example',
					role: 'member',
					joinedAt: '2026-11-26T00:00:00Z',
					you: false
				}
			],
			invitations: []
		});

		const screen = await render(TeamView);
		await expect.element(screen.getByTestId('members')).toBeVisible();
		expect(screen.container.querySelector('[data-testid="revoke-user-keys"]')).toBeNull();
		await screen.unmount();
	});
});
