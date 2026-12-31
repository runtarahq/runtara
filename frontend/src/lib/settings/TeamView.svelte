<script lang="ts">
	import { ApiRequestError, management } from '#lib/api/client.js';
	import type { Invitation, Member, MemberRole, People } from '#lib/api/types.js';
	import { hasTree, spaceTree } from '#lib/app/app.svelte.js';
	import { canManageWorkspace, session, sessionConfig } from '#lib/app/session.svelte.js';
	import { ago, plural } from '#lib/domain/format.js';
	import SectionHead from '#lib/items/SectionHead.svelte';
	import {
		INVITE_ROLES,
		inviteInitials,
		looksLikeEmail,
		parseInviteTokens,
		roleName
	} from '#lib/setup/copy.js';
	import { setPage } from '#lib/shell/shell.svelte.js';
	import Button from '#lib/ui/Button.svelte';
	import Dialog from '#lib/ui/Dialog.svelte';
	import LoadError from '#lib/ui/LoadError.svelte';

	// Your team (03, "Settings"): who is in, who is invited, inviting more, and (for an owner or
	// admin) changing roles and removing people. The server holds the rules.
	setPage({ plain: [{ label: 'Settings', href: '/settings' }, { label: 'Your team' }] });
	const admin = $derived(canManageWorkspace());
	let people = $state<People | null>(null);
	const isLocalAuth = $derived(
		people?.authMode === 'local' ||
			session.me?.auth_provider === 'local' ||
			sessionConfig()?.authMode === 'local' ||
			session.me?.user_id === 'local'
	);
	const isTrustProxyAuth = $derived(
		people?.authMode === 'trust_proxy' ||
			session.me?.auth_provider === 'trust_proxy' ||
			sessionConfig()?.authMode === 'trust_proxy'
	);
	const invitationsSupported = $derived(
		people?.invitationsSupported ?? session.me?.invitations_supported ?? !isLocalAuth
	);
	// Only an owner may make, change or remove an owner (the server's rule): an admin is not
	// offered it. With roles not enforced, everything is offered.
	const owner = $derived(!session.me?.role || session.me.role === 'owner');
	const roles = $derived(owner ? INVITE_ROLES : INVITE_ROLES.filter((r) => r.id !== 'owner'));
	const mayChange = (m: Member) => admin && !m.you && (owner || m.role !== 'owner');

	let loadError = $state(false);
	function load() {
		loadError = false;
		management.people().then(
			(p) => (people = p),
			() => (loadError = true)
		);
	}
	load();

	let emails = $state('');
	let role = $state<MemberRole>('member');
	let spaceId = $state<string>('');
	let sending = $state(false);
	let result = $state<string | null>(null);
	let error = $state<string | null>(null);
	// The links of the invitations just made: shown once, as the server keeps none.
	let links = $state<Invitation[]>([]);
	let copied = $state<string | null>(null);
	const list = $derived(parseInviteTokens(emails));
	const valid = $derived(list.filter(looksLikeEmail));
	const notEmails = $derived(list.filter((e) => !looksLikeEmail(e)));
	const spaces = $derived(hasTree() ? spaceTree().spaces.filter((s) => s.parentId !== null) : []);

	async function invite(e: SubmitEvent) {
		e.preventDefault();
		if (!valid.length) return;
		sending = true;
		error = null;
		result = null;
		try {
			const r = await management.invite({ emails: valid, role, spaceId: spaceId || null });
			links = r.invitations.filter((i) => i.link);
			const parts: string[] = [];
			if (r.invitations.length)
				parts.push(`Invited ${plural(r.invitations.length, 'person', 'people')}.`);
			const member = r.skipped.filter((s) => s.reason === 'member').map((s) => s.email);
			const invited = r.skipped.filter((s) => s.reason === 'invited').map((s) => s.email);
			const invalid = r.skipped.filter((s) => s.reason === 'invalid').map((s) => s.email);
			if (member.length)
				parts.push(`${member.join(', ')} ${member.length === 1 ? 'is' : 'are'} already in.`);
			if (invited.length)
				parts.push(
					`${invited.join(', ')} ${invited.length === 1 ? 'was' : 'were'} already invited.`
				);
			if (invalid.length)
				parts.push(
					`${invalid.join(', ')} ${invalid.length === 1 ? 'is not an email address' : 'are not email addresses'}.`
				);
			result = parts.join(' ');
			// Keep what could not be sent and is worth fixing (not ones already in or invited).
			emails = parseInviteTokens(
				[...r.skipped.filter((x) => x.reason === 'invalid').map((x) => x.email), ...notEmails].join(
					' '
				)
			).join(', ');
			load();
		} catch (err) {
			error = err instanceof ApiRequestError ? err.message : 'The invitations could not be sent.';
		} finally {
			sending = false;
		}
	}

	// Anything that takes access away or hands over the workspace is confirmed first.
	let confirm = $state<{
		title: string;
		text: string;
		action: string;
		variant?: 'danger' | 'primary';
		run: () => Promise<void>;
	} | null>(null);
	let confirming = $state(false);
	async function doConfirm() {
		if (!confirm || confirming) return;
		confirming = true;
		try {
			await confirm.run();
		} finally {
			confirming = false;
			confirm = null;
		}
	}

	let inviteActionError = $state<string | null>(null);
	function revoke(i: Invitation) {
		confirm = {
			title: `Withdraw the invitation to ${i.email}?`,
			text: 'Its link stops working. You can invite them again later.',
			action: 'Withdraw',
			variant: 'danger',
			run: async () => {
				inviteActionError = null;
				try {
					await management.revokeInvitation(i.id);
				} catch (err) {
					inviteActionError =
						err instanceof ApiRequestError ? err.message : 'The invitation could not be withdrawn.';
				} finally {
					load();
				}
			}
		};
	}

	// A waiting invitation's link is shown only once: renewing issues a fresh link atomically.
	let renewing = $state<string | null>(null);
	// New links made from the list: copied from their row, not repeated above it.
	let renewed = $state<Invitation[]>([]);
	async function newLink(i: Invitation) {
		if (renewing) return;
		renewing = i.id;
		inviteActionError = null;
		try {
			const next = await management.renewInvitation(i.id);
			if (next.link) renewed = [next, ...renewed];
		} catch (err) {
			inviteActionError =
				err instanceof ApiRequestError ? err.message : 'A new link could not be made.';
		} finally {
			load();
			renewing = null;
		}
	}

	async function copy(i: Invitation, source: 'invite' | 'list' = 'invite') {
		if (!i.link) return;
		const fail = () => {
			const msg = 'Could not copy automatically. Copy the link manually instead.';
			if (source === 'list') inviteActionError = msg;
			else error = msg;
		};
		if (!navigator.clipboard?.writeText) {
			fail();
			return;
		}
		try {
			await navigator.clipboard.writeText(i.link);
			copied = i.id;
			if (source === 'list') inviteActionError = null;
			else error = null;
		} catch {
			fail();
		}
	}

	let memberError = $state<string | null>(null);
	let memberStatus = $state<string | null>(null);
	let updatingRole = $state<string | null>(null);
	const roleWithArticle = (r: MemberRole) =>
		r === 'admin' || r === 'owner'
			? `an ${roleName(r).toLowerCase()}`
			: `a ${roleName(r).toLowerCase()}`;
	async function setRole(m: Member, next: MemberRole, select: HTMLSelectElement) {
		memberError = null;
		updatingRole = m.id;
		try {
			await management.setRole(m.id, next);
		} catch (err) {
			// The list keeps showing what is saved, not what was refused.
			select.value = m.role;
			memberError = err instanceof ApiRequestError ? err.message : 'The role could not be changed.';
		} finally {
			updatingRole = null;
		}
		load();
	}
	function change(m: Member, next: MemberRole, select: HTMLSelectElement) {
		if (next === m.role) return;
		const who = m.name ?? m.email;
		if (next === 'owner' || m.role === 'owner') {
			confirm = {
				title: `Make ${who} ${roleWithArticle(next)}?`,
				text:
					next === 'owner'
						? 'Owners can change everything here, including the workspace itself and who owns it.'
						: `${who} will no longer own the workspace.`,
				action: next === 'owner' ? 'Make owner' : 'Change role',
				variant: next === 'owner' ? 'primary' : 'danger',
				run: () => setRole(m, next, select)
			};
			// Until confirmed, the list shows what is saved.
			select.value = m.role;
			return;
		}
		void setRole(m, next, select);
	}

	let removingId = $state<string | null>(null);
	let revokingKeysId = $state<string | null>(null);
	function remove(m: Member) {
		if (removingId) return;
		const who = m.name ?? m.email;
		confirm = {
			title: `Remove ${who}?`,
			text: `${who} loses access at once. Any API keys they made stop working. Their workflows and runs stay.`,
			action: 'Remove',
			variant: 'danger',
			run: async () => {
				memberError = null;
				memberStatus = null;
				removingId = m.id;
				try {
					await management.removeMember(m.id);
				} catch (err) {
					memberError =
						err instanceof ApiRequestError ? err.message : `${who} could not be removed.`;
				} finally {
					removingId = null;
				}
				load();
			}
		};
	}
	function revokeUserKeys(m: Member) {
		if (revokingKeysId) return;
		const who = m.name ?? m.email;
		confirm = {
			title: `Revoke ${who}'s API keys?`,
			text: `All active API keys made by ${who} stop working at once. Their workspace access stays.`,
			action: 'Revoke keys',
			variant: 'danger',
			run: async () => {
				memberError = null;
				memberStatus = null;
				revokingKeysId = m.id;
				try {
					const res = await management.revokeUserKeys(m.id);
					memberStatus =
						res.revoked > 0
							? `Revoked ${plural(res.revoked, 'active API key')} for ${who}.`
							: `No active API keys were found for ${who}.`;
				} catch (err) {
					memberError =
						err instanceof ApiRequestError
							? err.message
							: `${who}'s API keys could not be revoked.`;
				} finally {
					revokingKeysId = null;
				}
			}
		};
	}
	function leave() {
		confirm = {
			title: 'Leave this workspace?',
			text: 'You lose access at once, and need a new invitation to come back. Your API keys stop working.',
			action: 'Leave',
			variant: 'danger',
			run: async () => {
				memberError = null;
				try {
					await management.leave();
					// Start over: the workspace list no longer has this one.
					location.href = '/';
				} catch (err) {
					memberError =
						err instanceof ApiRequestError ? err.message : 'You could not leave the workspace.';
				}
			}
		};
	}
	function inviteSpaceName(id: string | null | undefined): string | null {
		if (!id || !hasTree()) return null;
		return spaceTree().get(id)?.name ?? null;
	}
</script>

<div class="mx-auto max-w-narrow px-4 pt-8 pb-16 sm:px-8" data-testid="team">
	<h1 class="page-heading">Your team</h1>
	<p class="mt-2 text-secondary" data-testid="team-line">
		{#if people}
			{#if people.members.length === 0 && isLocalAuth}
				Local sign-in mode · 1 local user{people.invitations.length
					? ` · ${plural(people.invitations.length, 'invitation')} waiting`
					: ''}
			{:else}
				{plural(people.members.length, 'member')}{people.invitations.length
					? ` · ${plural(people.invitations.length, 'invitation')} waiting`
					: ''}
			{/if}
		{:else}&nbsp;{/if}
	</p>

	{#if admin}
		<section class="mt-8" aria-label="Invite" data-testid="invite">
			<SectionHead title="INVITE" />
			{#if !invitationsSupported}
				{#if isLocalAuth}
					<p
						class="mt-2 rounded-container border border-waiting-border bg-waiting-surface px-4 py-3 text-body text-waiting-text"
						role="status"
						data-testid="invite-unavailable-local"
					>
						Email invitations aren't available in local single-user sign-in mode. Configure an
						identity provider (<code>AUTH_PROVIDER=oidc</code>) to invite teammates and enforce
						multi-user roles.
					</p>
				{:else if isTrustProxyAuth}
					<p
						class="mt-2 rounded-container border border-waiting-border bg-waiting-surface px-4 py-3 text-body text-waiting-text"
						role="status"
						data-testid="invite-unavailable-trust-proxy"
					>
						Email invitations aren't available in reverse-proxy auth mode (<code>
							AUTH_PROVIDER=trust_proxy
						</code>). Add members through your identity proxy or with
						<code>runtara-server members add</code>, or configure an identity provider (<code>
							AUTH_PROVIDER=oidc
						</code>).
					</p>
				{:else}
					<p
						class="mt-2 rounded-container border border-waiting-border bg-waiting-surface px-4 py-3 text-body text-waiting-text"
						role="status"
						data-testid="invite-unavailable"
					>
						Email invitations are disabled in this auth configuration. Enable
						<code>OAUTH2_TRUST_JWT_EMAIL=true</code> if your proxy verifies email claims, or add
						members with <code>runtara-server members add</code>.
					</p>
				{/if}
			{:else}
				<form
					class="mt-2 flex flex-col gap-3 rounded-container border border-hairline p-4"
					onsubmit={invite}
				>
					<label class="flex flex-col gap-1.5">
						<span class="text-support font-medium">Email addresses</span>
						<textarea
							class="min-h-16 rounded-control border border-hairline px-3 py-2 text-body focus:border-border-focus"
							placeholder="name@company.com, another@company.com"
							bind:value={emails}
							data-testid="invite-emails"></textarea>
						<span class="text-meta text-muted">
							Separate them with commas, spaces or new lines.
						</span>
					</label>
					<div class="flex flex-wrap items-end gap-3">
						<label class="flex flex-col gap-1.5">
							<span class="text-support font-medium">Role</span>
							<select
								class="h-9 rounded-control border border-hairline bg-white px-2.5 text-body"
								bind:value={role}
								data-testid="invite-role"
							>
								{#each roles as r (r.id)}<option value={r.id}>{r.name}</option>{/each}
							</select>
						</label>
						{#if spaces.length > 0}
							<label class="flex flex-col gap-1.5">
								<span class="text-support font-medium">Works in</span>
								<select
									class="h-9 rounded-control border border-hairline bg-white px-2.5 text-body"
									bind:value={spaceId}
									data-testid="invite-space"
								>
									<option value="">The whole company</option>
									{#each spaces as s (s.id)}
										<option value={s.id}>{spaceTree().fullPath(s.id)}</option>
									{/each}
								</select>
							</label>
						{/if}
						<!-- As tall as the selects beside it; the full width on a phone. -->
						<Button
							class="h-9 max-sm:w-full"
							variant="primary"
							type="submit"
							disabled={!valid.length || sending}
							testid="send-invites"
						>
							{valid.length > 1 ? `Send ${valid.length} invitations` : 'Send invitation'}
						</Button>
					</div>
					<p class="text-support text-muted" data-testid="invite-role-help">
						{INVITE_ROLES.find((r) => r.id === role)?.help}
					</p>
					{#if notEmails.length}<p class="text-support text-waiting-text" data-testid="not-emails">
							{notEmails.join(', ')}
							{notEmails.length === 1 ? 'is not an email address' : 'are not email addresses'}.
						</p>{/if}
					{#if result}<p
							class="text-support text-secondary"
							role="status"
							data-testid="invite-result"
						>
							{result}
						</p>{/if}
					{#if error}<p class="text-support text-failed-text" role="alert">{error}</p>{/if}
					{#if links.length}
						<ul class="flex flex-col gap-1.5" data-testid="invite-links">
							{#each links as i (i.id)}
								<li class="flex flex-wrap items-center gap-x-3 gap-y-1 text-support">
									<span class="min-w-0 flex-1 truncate">{i.email}</span>
									{#if i.emailed}<span class="text-muted">
											emailed
										</span>{:else if i.emailed === false}<span class="text-waiting-text">
											not emailed — copy and send link
										</span>{/if}
									<Button
										variant="text"
										onclick={() => copy(i, 'invite')}
										testid="copy-invite-link"
									>
										{copied === i.id ? 'Copied' : 'Copy link'}
									</Button>
								</li>
							{/each}
						</ul>
					{/if}
					<p class="text-support text-muted">
						Each invitation is a link that works for 7 days, for the email it was sent to. After you
						leave this page, the link isn't shown again — use New link to issue a replacement.
					</p>
				</form>
			{/if}
		</section>
	{/if}

	{#if loadError}
		<LoadError what="Your team" onretry={load} />
	{:else if people}
		{#if people.invitations.length}
			<section class="mt-8" aria-label="Invitations" data-testid="invitations">
				<SectionHead title="INVITATIONS · {people.invitations.length}" />
				{#if inviteActionError}<p
						class="mt-2 text-support text-failed-text"
						role="alert"
						data-testid="invitation-error"
					>
						{inviteActionError}
					</p>{/if}
				<ul class="mt-2 rounded-container border border-hairline">
					{#each people.invitations as i (i.id)}
						{@const spaceLabel = inviteSpaceName(i.spaceId)}
						{@const fresh = [...renewed, ...links].find(
							(l) => l.email.toLowerCase() === i.email.toLowerCase() && l.link
						)}
						<li
							class="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-row px-4 py-2.5 text-support first:border-t-0"
							data-testid="invitation"
						>
							<span class="min-w-0 flex-1 truncate font-medium">{i.email}</span>
							<span class="min-w-18 shrink-0 text-secondary">
								{spaceLabel ? `${roleName(i.role)} · ${spaceLabel}` : roleName(i.role)}
							</span>
							<span class="w-full text-muted sm:w-60">
								invited {ago(i.invitedAt)}{i.invitedByName ? ` by ${i.invitedByName}` : ''}
							</span>
							{#if admin && fresh}<Button
									variant="text"
									onclick={() => copy(fresh, 'list')}
									testid="copy-new-link"
								>
									{copied === fresh.id ? 'Copied' : 'Copy link'}
								</Button>{:else if admin}<Button
									variant="text"
									disabled={renewing !== null}
									onclick={() => void newLink(i)}
									testid="new-invite-link"
								>
									New link
								</Button>{/if}{#if admin}<Button
									variant="text"
									onclick={() => revoke(i)}
									testid="revoke-invitation"
								>
									Revoke
								</Button>{/if}
						</li>
					{/each}
				</ul>
			</section>
		{/if}

		<section class="mt-8" aria-label="Members" data-testid="members">
			<SectionHead title="MEMBERS · {people.members.length}" />
			{#if memberError}<p
					class="mt-2 text-support text-failed-text"
					role="alert"
					data-testid="member-error"
				>
					{memberError}
				</p>{/if}
			{#if memberStatus}<p
					class="mt-2 text-support text-secondary"
					role="status"
					data-testid="member-status"
				>
					{memberStatus}
				</p>{/if}
			{#if people.members.length === 0 && isLocalAuth}
				<p
					class="mt-2 rounded-container border border-hairline bg-tint px-4 py-3 text-support text-secondary"
					data-testid="local-auth-notice"
				>
					Local sign-in mode is active ({session.me?.name || 'Local User'}). Connect an identity
					provider (OIDC) to manage multiple workspace members and enforce roles.
				</p>
			{:else}
				<ul class="mt-2 rounded-container border border-hairline">
					{#each people.members as m (m.id)}
						<li
							class="flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-row px-4 py-2.5 text-support first:border-t-0"
							data-testid="member"
						>
							<span
								class="inline-flex size-7 shrink-0 items-center justify-center rounded-full bg-row-2 text-micro font-semibold text-secondary"
								aria-hidden="true"
							>
								{inviteInitials(m.name, m.email)}
							</span>
							<span class="min-w-0 flex-1">
								<span class="block truncate font-medium">
									{m.name ?? m.email}{m.you ? ' (you)' : ''}
								</span>
								{#if m.name}<span class="block truncate text-muted">{m.email}</span>{/if}
							</span>
							{#if mayChange(m)}
								<select
									class="h-8 w-28 shrink-0 rounded-control border border-hairline bg-white px-2 text-support disabled:opacity-50"
									value={m.role}
									disabled={updatingRole === m.id}
									onchange={(e) => change(m, e.currentTarget.value as MemberRole, e.currentTarget)}
									aria-label="Role of {m.name ?? m.email}"
									data-testid="member-role"
								>
									{#each roles as r (r.id)}<option value={r.id}>{r.name}</option>{/each}
								</select>
							{:else}
								<span class="w-28 shrink-0 px-2 text-secondary" data-testid="member-role-text">
									{roleName(m.role)}
								</span>
							{/if}
							<span class="hidden w-32 text-muted sm:block">joined {ago(m.joinedAt)}</span>
							<!-- Consistent action area so every row's role column lines up. -->
							<span class="flex shrink-0 items-center justify-end gap-3 sm:min-w-36">
								{#if m.you && !isLocalAuth}<Button
										variant="text"
										onclick={leave}
										testid="leave-workspace"
									>
										Leave
									</Button>{:else if mayChange(m)}<Button
										variant="text"
										disabled={revokingKeysId === m.id}
										onclick={() => revokeUserKeys(m)}
										testid="revoke-user-keys"
									>
										Revoke keys
									</Button><Button
										variant="text"
										disabled={removingId === m.id}
										onclick={() => remove(m)}
										testid="remove-member"
									>
										Remove
									</Button>{/if}
							</span>
						</li>
					{/each}
				</ul>
			{/if}
		</section>
	{/if}
</div>

{#if confirm}
	<Dialog
		open={true}
		title={confirm.title}
		onclose={() => {
			if (!confirming) confirm = null;
		}}
	>
		<p class="mt-4 text-support text-secondary" data-testid="confirm-text">{confirm.text}</p>
		<div class="mt-5 flex justify-end gap-2">
			<Button variant="text" disabled={confirming} onclick={() => (confirm = null)}>Cancel</Button>
			<Button
				variant={confirm.variant ?? 'danger'}
				disabled={confirming}
				onclick={() => void doConfirm()}
				testid="confirm-action"
			>
				{confirm.action}
			</Button>
		</div>
	</Dialog>
{/if}
