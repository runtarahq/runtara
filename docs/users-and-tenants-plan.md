# Users and tenants in runtara: plan

Status: proposal, 2026-12-01. Covers runtara (server), runtara-frontend
(`feature/ui-redesign`, PR #13, the console this is built against) and
runtara-cloud, and what it means for Auth0.

## 1. The problem, stated precisely

Authentication answers *who is this* (an issuer and a subject). Authorization
answers *what may they do here*: which tenants they belong to, with which
role. The products that get this right (GitHub, Slack, Linear, Grafana,
Sentry) keep the first in an identity provider and the second in the
product's own database. The identity provider never knows what a workspace
is.

runtara splits it three ways today, and none of the three owns it:

- **runtara** enforces roles. It reads `{tenant}:member:{sub}` from Valkey on
  every request (`middleware/auth.rs`, `valkey/auth.rs`), but it has no record
  of its own. With no one writing those keys, self-hosted runs with
  membership `disabled`. `local` and `trust_proxy` make every caller an owner,
  and `/me` hides user management. Every user feature therefore has two code
  paths, or a patch.
- **runtara-cloud's customer plane** owns users, memberships and invitations
  in its own database. It copies them into Valkey, and a reconcile loop runs
  every five minutes. A `member_removed` stream exists only so runtara can
  revoke the removed user's API keys.
- **Auth0** is half in it. The console asks for an Auth0 Organization
  (`organization` parameter, the `org_id` scope, a new sign-in when it does
  not match). runtara requires an `org_id` claim unless membership is
  required. Tokens must carry `jti` (from an Auth0 Action) before membership
  is checked at all.

What it costs:

- Self-hosted has no users.
- Cloud user features are a second product.
- Attribution is a raw subject (`auth0|…`) or nothing.
- A tenant's Valkey user can write its own member keys: the read-write
  `{tenant}:*` pattern covers `{tenant}:member:*` (runtara-cloud
  `tests/valkey.rs`), so a tenant process could grant itself.

## 2. The target, in one paragraph

The identity provider only authenticates: any OIDC issuer, chosen by
configuration. runtara owns the members of each tenant, their roles and the
invitations to it, as ordinary rows of the tenant in runtara's own database,
behind the row-level security every tenant table already has. Every request
reads the caller's role from that row. Tenant selection, invitations, role
changes and removal are runtara's API and the console's pages, the same in
self-hosted and cloud. The cloud adds only what is not runtara's to have:
hosted login (Auth0), signup and billing, plans, provisioning and
operations, and premium agents.

## 3. Decisions, and why

| # | Decision | Why, and what it replaces |
|---|---|---|
| D1 | **Membership is a tenant's row.** `workspace_members` (already tenant-scoped, RLS) becomes the record of who belongs, with their role. No platform-level `users` table. | A membership is a tenant's data. It needs no cross-tenant table and fits the scope rules as they are. A user's identity is the subject of the deployment's one issuer; a surrogate id buys nothing. |
| D2 | **The role is read from Postgres on every request.** This replaces Valkey `{t}:member:{sub}`. | It is one primary-key lookup in the tenant's scope, in a request that already uses Postgres. Removing the Valkey copy removes the reconcile loop, the cloud's sink, the `member_removed` stream and its consumer, and the ACL hole. A removal takes effect on the next request with no propagation step. Self-hosted needs no Valkey for it. |
| D3 | **Only the engine writes memberships and invitations.** The API role gets `SELECT`, plus `UPDATE (space_ids)` for teams. | "The engine takes nothing on the API's word" (AGENTS.md). Authorization data cannot be writable by the side that is checked by it. Writes are `Engine` operations (`wire.rs`), as every other write the engine owns. |
| D4 | **"My tenants" is an engine operation in `system` scope** that answers only for the verified caller's own subject. | It is the one cross-tenant read, and it is narrow. All cloud processes share `runtara_server`, so any process can answer it. Today `/me/tenants` scans served tenants in Valkey and so sees only one process's tenants. |
| D5 | **Tokens need only `iss`, `sub`, `aud` and `exp`.** Email and name come from the issuer's `userinfo` endpoint, fetched by the engine when someone accepts an invitation. | This works with any OIDC provider and needs no Auth0 Action and no claims namespace. `org_id`, `tenant_slug` and the `jti` requirement are removed. |
| D6 | **Drop the JWT revocation denylist** (`{t}:token:revoked:{jti}`). | Membership is checked on every request, so removing a member already cuts every token they hold. Nothing ever writes the denylist (`revoke_token` is never called in runtara-cloud). API keys keep their database revocation. |
| D7 | **Invitations are links, and SMTP sends them when configured.** The token is 32 random bytes, only its SHA-256 is stored, it lasts 7 days, and only the verified email it was sent to may accept it. | This ports the customer plane's tested rules verbatim. The console always shows a copyable link. SMTP (`RUNTARA_SMTP_URL`, `RUNTARA_MAIL_FROM`) sends it when configured. |
| D8 | **Superseded (2026-12): tenants are rows of the server database's `tenants` table, kept with `runtara-server tenants`; see the changelog.** ~~Tenants stay as configuration.~~ Their existence comes from `TENANT_ID` / `RUNTARA_SERVED_TENANTS` and the cloud operator. runtara gains two commands to seat people: `runtara-server invite` (prints the link) and `runtara-server members add` (seats a known subject). | Creating a tenant is provisioning (databases, services, seal keys), not a user action. This is the same pattern as `object-model set` and `oauth-apps put`, and the cloud agent already runs such commands. A self-hosted owner is bootstrapped with one `invite`. |
| D9 | **`local` and `trust_proxy` stay as they are.** The single operator is an owner, and there is no people management. | They mean "no identity provider". Anyone who wants users configures OIDC; Keycloak, Authentik, Zitadel, Entra, Okta and Auth0 all work. |
| D10 | **No `MembershipPolicy`.** With `oidc` the role is always checked; there is no `disabled`/`logging`/`required` rollout switch. | The rollout switch existed because the record lived elsewhere. Removed outright, with no compatibility path. |

Rejected alternatives:

- **Keeping Valkey as a read cache.** Two sources and a reconcile loop, to
  save a lookup that costs about 0.2 ms.
- **A global `users` table.** It needs cross-tenant access for no gain.
- **Auth0 Organizations as the tenant model.** It ties tenancy to one vendor,
  and self-hosted cannot have it.
- **A role claim in the token.** Revocation would lag by the token's
  lifetime, and the identity provider would have to know runtara's roles.

## 4. runtara (server)

### 4.1 Remove

- `auth/mod.rs`: `MembershipPolicy`, `set_membership_policy`,
  `membership_policy`, and `RUNTARA_AUTH_MEMBERSHIP_POLICY`.
- `JwtConfig.require_org_id` and `JwtConfig.require_jti`, plus
  `RUNTARA_AUTH_REQUIRE_JTI`.
- In `jwt_validator.rs`, the `org_id` and `tenant_slug` claims.
- In `auth/providers/oidc.rs`, the `org_id` branch. The tenant is now the
  request's, else the primary.
- `valkey/auth.rs`: the member and revocation functions and
  `RUNTARA_AUTH_LEGACY_MEMBER_KEYS`. Keep `tenant_status`.
- `middleware/auth.rs`: `resolve_membership` and
  `resolve_api_key_membership` in their Valkey form, `MembershipDenial`'s
  Valkey and `jti` cases, and the revocation checks.
- `valkey/control_events.rs` (the consumer handles only `member_removed` and
  `member_disabled`) and its start in `server.rs`.
- In `api_keys.rs`, the Valkey argument of `revoke_user_keys_before`. That
  revocation becomes database-only.
- The `*:member:*`, `member:*`, `*:token:revoked:*`, `token:revoked:*` and
  `*:control` lines in `scripts/roles/api-valkey-user.acl`, and their copy in
  `docker-compose.roles.yml`.
- In `api/repositories/spaces.rs`, `upsert_member` as an access path.
  `ensure_workspace_and_top_space` (`api/services/spaces.rs:918`) stops
  seating whoever calls under `oidc`: today it would make any authenticated
  caller a member. It keeps seating the single operator under `local` and
  `trust_proxy`.
- The "UI-only" status of `user_management:access` (`authz/mod.rs`): it now
  gates the routes in 4.3.

### 4.2 Data (one forward migration)

Changes to `workspace_members`:

```sql
ALTER TABLE workspace_members
  ADD COLUMN invited_by TEXT,
  ADD COLUMN removed_at TIMESTAMPTZ;   -- kept so attribution still has a name
```

The new `workspace_invitations` table. This is a fresh table: the
proof-of-concept one held no token and was dropped by
`20261201000000_drop_workspace_invitations.sql`.

```sql
CREATE TABLE workspace_invitations (
  id TEXT PRIMARY KEY, org_id TEXT NOT NULL,
  email TEXT NOT NULL, role TEXT NOT NULL CHECK (role IN ('owner','admin','member','viewer')),
  space_id TEXT REFERENCES spaces(id),
  token_sha256 TEXT NOT NULL UNIQUE,
  invited_by TEXT, created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
  expires_at TIMESTAMPTZ NOT NULL,
  accepted_at TIMESTAMPTZ, accepted_by TEXT
);
-- row-level security as every tenant table; one open invitation per email:
CREATE UNIQUE INDEX ON workspace_invitations (org_id, lower(email)) WHERE accepted_at IS NULL;
```

Database grants:

- `api-database-role.sql`: the API gets `SELECT` on both tables and
  `UPDATE (space_ids, updated_at)` on `workspace_members`. `INSERT` and
  `DELETE` on `workspace_members` are revoked.
- The copy in `docker-compose.roles.yml` changes to match.
- `migrate_tenant.rs` lists `workspace_invitations` again.

### 4.3 API (the console's existing contract, now real)

| Route | Who | Engine operation |
|---|---|---|
| `GET /api/runtime/{t}/people` → `{members, invitations}` | any member | none: the API reads its grant |
| `POST /api/runtime/{t}/people/invitations` `{emails, role, spaceId?}` → `{invitations:[…, link], skipped}` | `user_management:access`; only an owner invites an owner | `invite` |
| `DELETE /api/runtime/{t}/people/invitations/{id}` | `user_management:access` | `revoke_invitation` |
| `PATCH /api/runtime/{t}/people/{userId}` `{role}` | `user_management:access`; an admin cannot touch owners; the last owner stays | `set_member_role` |
| `DELETE /api/runtime/{t}/people/{userId}` | the same rules; revokes the user's API keys in the same transaction | `remove_member` |
| `POST /api/runtime/{t}/invitations/accept` `{token}` → `{tenant, role}` | any authenticated caller (`as_a_member = false`) | `accept_invitation` |
| `GET /api/runtime/me/tenants` → `{tenants:[{id, name, role}]}` | any authenticated caller (`as_a_member = false`) | `my_tenants`, in `system` scope |

How the new pieces fit the existing machinery:

- **Engine operations.** Each operation is a message in `engine/wire.rs` and a
  method of `RemoteEngine`. Its `needs` come from `permission_for`, which
  `engine::remote::tests` checks.
- **Accepting an invitation** follows the customer plane, `lib.rs:911-996`:
  1. The verified email comes from `userinfo`.
  2. It must equal the invitation's email.
  3. The invitation must not be expired or already accepted.
  4. The inviter must still hold the right to grant the role.
  5. The new role is `max(existing, invited)`.
  6. The row is upserted and the event is audited (`member.add`).
- **The role checks** follow `manager` in `lib.rs:826-844` and the
  set-role and remove rules in `lib.rs:1081-1179`. Changes are serialized per
  tenant with `pg_advisory_xact_lock`.
- **The per-request check** in `middleware/auth.rs::verify`:

  ```sql
  SELECT role FROM workspace_members
  WHERE org_id = $1 AND user_id = $2 AND removed_at IS NULL
  ```

  It runs in the requested tenant's scope. An API key runs the same query with
  its `issuing_user_id`. The engine's listener uses the same function, so
  both sides change together.
- **`/me`.** The role comes from that row, and the name and email from the
  row. `user_management:access` is reported under `oidc` only.
- **Onboarding.** The getting-started `invite` item returns as `done` when the
  tenant has more than one member or an open invitation.

### 4.4 Commands

- `runtara-server invite --tenant T --email E --role R` prints the accept link
  once. This is how a self-hosted install gets its first owner, and how the
  cloud operator seats an owner it was given by email.
- `runtara-server members add --tenant T --subject S --email E --role R`
  seats a subject that is already known, such as a paid signup's payer.

Both follow `boot.rs`'s `parse_args`/`run` modules and run in the `system`
scope.

### 4.5 Configuration that remains

- `AUTH_PROVIDER=oidc`
- `OAUTH2_ISSUER`, `OAUTH2_AUDIENCE`, `OAUTH2_JWKS_URI` (or discovery)
- `RUNTARA_UI_PUBLIC_URL`, which the links are built on:
  `{ui}/invitations/accept?tenant={t}&token={token}`
- Optionally `RUNTARA_SMTP_URL` and `RUNTARA_MAIL_FROM`

### 4.6 Docs

Add `docs/users.md`, which replaces the missing
`docs/security/user-management-contracts.md` that the code cites in about 15
places. Update those references and AGENTS.md.

## 5. runtara-frontend (`feature/ui-redesign`)

The inventory is from `bba67f5`. The paths below are in that branch.

### 5.0 Now (before PR #13 merges)

The branch still sends and reads invitation fields that `main` no longer has
since `9d62581a`:

- `people.invitations.length` throws (`TeamView.svelte:89,167`,
  `SettingsView.svelte:234`).
- `SetupFlow.svelte:273,290,306` reads `res.data.invitations`.

Decided: phase 2 is built on top of PR #13 (`feature/ui-redesign`), so these
reads are replaced by the new people and onboarding code rather than patched.

### 5.1 Authentication: any OIDC issuer

- **`src/lib/app/auth.ts`.** Delete the hard-coded Auth0 metadata (`:62-69`)
  and let `oidc-client-ts` read discovery from `authority`. Logout then comes
  from `end_session_endpoint`. Delete the `organization` parameter (`:47,57`),
  the `org_id` scope (`:55`) and the mismatch re-login (`:86-92`). The scope
  becomes `openid email profile`. `audience` becomes optional: Auth0 needs it
  for a JWT access token, other issuers ignore it.
- **Refresh tokens instead of iframe silent renew.** Add the
  `offline_access` scope and `useRefreshToken`. Iframe renewal breaks under
  third-party-cookie blocking whenever the issuer is not on the console's own
  domain; that is today's Auth0 setup.
- **`config.ts` and `docker/render-config.sh`.** Remove `oidcOrganizations`
  and `userManagementUrl`.

### 5.2 Tenant selection

- **`session.svelte.ts`.** In `resolveWorkspace` (`:164-193`), delete the
  `org_id` branch. The order becomes the configured `tenantId`, then the
  remembered choice if it is still listed, then `/me/tenants`.
  `pickWorkspace` (`:209-213`) switches without a new sign-in: tokens are no
  longer bound to a tenant.
- **`SessionGate.svelte`.** The picker shows `name` and role, not the raw id.
- **`types.ts`.** `MyTenants` gains `name`.

### 5.3 People

- **`client.ts` `management`.** Add `setRole(userId, role)`,
  `removeMember(userId)` and `acceptInvitation(token)`. `invite` and
  `revokeInvitation` stay.
- **`TeamView.svelte`.**
  - Admins get a role select and Remove on each member. Port the rules and
    copy from runtara-cloud's `frontend/edition/MembersPage.tsx`.
  - Each invitation shows "Copy link" when the response carries `link`.
  - Delete the `userManagementUrl` link (`:16-18,200`).
- **`ProfileMenu.svelte`.** Delete "Manage users" (`:31-33,135-144`).
- **New route `src/routes/invitations/accept/+page.svelte`.** It sits outside
  the workspace gate but requires sign-in. It reads `?tenant&token`, calls
  `acceptInvitation`, then opens the tenant. Errors such as expired, or for
  another email, get plain copy.
- **`access.ts`.** `canManageWorkspace` uses `user_management:access` only.

### 5.4 Onboarding

- **`SetupFlow.svelte` page 6** invites directly with `management.invite`,
  with no staging, and lists what was sent with copyable links.
- **Page 7.** Delete the "invitations go out when you leave" banner
  (`:827-831`) and the skipped-on-finish warning (`:377-402`).
- **`types.ts`.** Delete `SetupInvite`, `invited` and `skipped` from
  `SetupState`.
- The getting-started `invite` item stays: the server returns it again.

### 5.5 The rest

- Regenerate the client: `npm run generate:api` against runtara `main`.
- Update `src/mocks/handlers.ts` and `engine.ts` to match: members, role
  changes, accept, and tenants with names.
- Update the specs listed in the inventory: `auth.spec.ts` (drop the
  Organizations cases), `access.spec.ts`, `session.spec.ts`,
  `SessionGate.svelte.spec.ts`, `TeamView.svelte.spec.ts`,
  `SetupFlow.svelte.spec.ts`, and the e2e files `access`, `settings`,
  `setup` and `busy`.
- Add one e2e run against a real server with a mock OIDC issuer. Today
  nothing runs the console against a real server.

## 6. runtara-cloud

### 6.1 Remove

From `runtara-cloud-customer`:

- **Routes:**
  - `GET /v1/me`
  - `GET /v1/me/tenants`
  - `POST /v1/invitations/accept`
  - `POST /v1/tenants/{t}/invitations`
  - `GET`, `PUT` and `DELETE` on `/v1/tenants/{t}/members[/{user}]`
- **Tables:** `customer_users` (signup keeps `email` on `customer_signups`),
  `customer_memberships` and `customer_invitations`.
- **Code:** the member sink, member reconcile and the `member_removed` XADD in
  `members.rs`; `mail.rs`, which moves to runtara (D7); and the internal
  `/internal/v1/tenants/{t}/owner` route.

From `runtara-cloud-operator`, `invite_owner` and the `customer.rs` call it
makes.

From the console edition (`frontend/edition/`): `MembersPage.tsx`,
`TenantsPage.tsx` (including `AcceptInvitationPage`), and `useCloudTenants`
and `noWorkspace`.

From deployment:

- **Service env:** `RUNTARA_AUTH_MEMBERSHIP_POLICY` and
  `RUNTARA_AUTH_LEGACY_MEMBER_KEYS`.
- **Customer env:** `CUSTOMER_INVITE_URL` and `CUSTOMER_SMTP_URL`.
- **Console config:** `oidcOrganizations`.
- **Valkey:** the tenant ACL no longer needs `{tenant}:member:*`, which closes
  the hole in §1. Its read-write `{tenant}:*` pattern still covers those keys,
  so it has to exclude them or become an explicit list.

### 6.2 Keep

- Tenants: plan, state, holds and Stripe subscription.
- Signups, Stripe Checkout and the webhook, the billing portal and plans.
- Allowances.
- The `tenant_status` and `tenant_allowance` Valkey records.
- Product events, the audit table for `tenant.*` events, and the `ops` views.
- The operator's provisioning and the fleet.

### 6.3 Add

- **Agent endpoint `POST /v1/tenants/{t}/members`.** It takes
  `{subject?, email, role}` and runs `runtara-server members add` when a
  subject is given, otherwise `runtara-server invite` and returns the link.
  This is the same shape as the existing `PUT /v1/tenants/{t}/object-model`.
- **Operator.**
  - At `enrolled → ready` it seats the owner through that endpoint, instead
    of `/internal/v1/tenants/{t}/owner`.
  - For a paid signup it passes the payer's subject. `customer_signups` then
    stores the subject, which it takes from the token at signup.
- **Signup and billing UI.** The SvelteKit console has no "edition" hook.
  Keep signup and billing as a small page the cloud serves itself, next to
  the console on the Cloudflare worker, using `/v1/signups`, `/v1/plans` and
  the billing portal. The console gets one optional config key,
  `accountUrl`, shown to owners as "Billing".
- **One-time import** (`runtara-cloud-customer export-members`): it writes
  `customer_memberships ⋈ customer_users` as `workspace_members` rows
  (`org_id = tenant_id`, `user_id = subject`, `email`, `name`, `role`,
  `joined_at = created`). Run it against `runtara_server` in `system` scope.
  Reissue open invitations instead of moving them, since the link format
  changes; there are only a few and they expire in 7 days.
- **The customer plane's own token check** for signup and billing: email
  comes from `userinfo` as in D5, so `CUSTOMER_OIDC_CLAIMS_NAMESPACE` and the
  Auth0 Action go away.

### 6.4 Cut-over (minimum code, short maintenance window)

1. Release runtara with 4.x, then stop the control services.
2. Run runtara's migrations, then `export-members`.
3. Start the services. Deploy the console (5.x) and the operator and customer
   changes.
4. Check: an owner signs in and sees their tenants; a removed member gets
   `NOT_A_MEMBER`.

There is no dual-read period. The window costs minutes; dual reads would cost
code that has to be deleted again.

## 7. Auth0: what changes

Auth0 stays the cloud's identity provider (Universal Login, social and
enterprise connections, MFA), used as a plain OIDC issuer.

- **Remove:**
  - Organizations: the console's `organization` parameter and the `org_id`
    scope.
  - The Post-Login Action, which put email, `email_verified` and name on
    access tokens and emitted `jti` (D5, D6).
- **Configure:**
  - One SPA application with refresh-token rotation, and one API, whose
    identifier is the `audience`.
  - RP-initiated logout enabled, so `end_session_endpoint` is in discovery.
  - The callback and logout URLs of the console.
- **Recommended:** a custom domain (`auth.runtara.dev`). The login page then
  carries your name and the session cookie is first-party.
- **Later (runtara-cloud plan C16):** enterprise SSO as Auth0 enterprise
  connections, plus, in runtara, "anyone with a verified `@acme.com` email may
  join tenant T as member". That is one table, built only when a customer asks.
- **Known limit:** the same person signing in through two connections (Google,
  then a password) gets two subjects. Invitations by email cover joining;
  account linking is Auth0's feature if it is ever needed.

Self-hosted works with any OIDC provider whose access tokens are JWTs:
Keycloak, Authentik, Zitadel, Entra ID, Okta or Auth0. Google's own OAuth is
not one; its access tokens are opaque.

## 8. Attribution (after the above)

With one subject per person and members kept after removal (`removed_at`),
attribution is "record the subject, show the member's name":

- **Runs:** record the person who started a run. The engine already knows the
  asker (`approvals::asked_by`). Add `started_by_user` to the execution
  request, and have the console show the name next to `startedBy`.
- **Decisions:** show `answered.by` (already sent) as a name.
- **API keys:** show `issuing_user_id` as a name.
- **Audit:** `audit_events.actor_user_id` is already the subject.

The console resolves names from `GET /people`. It needs no new endpoint.

## 9. Order of work

| Phase | Repo | Done when |
|---|---|---|
| 1 | runtara: 4.1 to 4.6 in one PR | With a mock OIDC issuer (port runtara-cloud's `e2e/mock_oidc.py`, plus `userinfo`), `e2e/test_served_tenants.sh` as a plain database role (row-level security binds) does: owner from `runtara-server invite` → accept → invite member → accept → member writes → viewer is denied → remove → next request `NOT_A_MEMBER`; `/me/tenants` lists two tenants by name. The unit tests carry the role rules over from `runtara-cloud-customer/tests/plane.rs`. |
| 2 | runtara-frontend: 5.1 to 5.5 on `feature/ui-redesign` | `npm run check`, `test` and `test:e2e` pass, plus one run against the phase 1 server and mock issuer: sign in, pick a tenant by name, invite, accept in a second browser, change a role, remove. |
| 3 | runtara-cloud: 6.1 to 6.4 | `e2e/test_customer_plane.sh` and `test_control_vm.sh`, rewritten: a provisioned owner is seated through the agent, a paid signup's payer is owner with no invitation, the console's members page manages people through runtara, and `export-members` keeps an existing member's access across the cut-over. |
| 4 | runtara + runtara-frontend: section 8 | Runs, decisions and API keys show a person's name. |

## 10. Size

Rough, to keep the minimum honest:

- **runtara:** about +900 lines (members service and rules, five engine
  operations, two commands, mail, migration, tests) and about −700 (Valkey
  membership and revocation, the policy, the control consumer, `org_id`).
- **runtara-frontend:** about +350 (accept page, role and remove, names in the
  picker) and about −250 (Organizations, the external user-management link,
  staged invitations).
- **runtara-cloud:** about −1,500 (users, memberships, invitations, mail,
  member sink and reconcile, three edition pages) and about +250 (agent
  endpoint, operator call, export, account page).

## 11. Decisions taken (2026-12-01)

1. The cloud cut-over (6.4) uses a short maintenance window. There is no
   dual-read period.
2. Phase 1 includes email over SMTP (`RUNTARA_SMTP_URL`,
   `RUNTARA_MAIL_FROM`), ported from runtara-cloud's `mail.rs`. Links are
   still always returned.
3. Phase 2 is built on top of PR #13 (`feature/ui-redesign`) with the updated
   UI. There is no stopgap.
