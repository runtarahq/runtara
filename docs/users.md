# Users, tenants and roles

The identity provider says who a caller is. runtara says what they may do,
from each tenant's own record of who belongs to it. Any OIDC issuer works:
Keycloak, Authentik, Zitadel, Entra ID, Okta or Auth0, among others.

## Who a caller is

`AUTH_PROVIDER` selects how a caller is identified:

| Provider | What it means |
|---|---|
| `oidc` | The caller presents a JWT access token from the configured issuer. |
| `local` | Anyone who reaches the server is the operator, with the role `owner`. It is safe only on a loopback bind. `RUNTARA_DEV_ROLE` changes the role for development. |
| `trust_proxy` | A reverse proxy has already authenticated the caller and names them in a header. They are the operator. |

With `oidc`, the token is checked against the following settings:

- `OAUTH2_ISSUER`
- `OAUTH2_JWKS_URI`
- `OAUTH2_AUDIENCE`, when it is set (required when `OAUTH2_TOKEN_HEADER` is set;
  `/mcp` inherits `OAUTH2_AUDIENCE` when `OAUTH2_TOKEN_HEADER` is set and
  `OAUTH2_MCP_AUDIENCE` is unset)
- `OAUTH2_TOKEN_HEADER`, optional: read raw proxy-signed JWTs exclusively from
  this header instead of `Authorization` (for example `x-goog-iap-jwt-assertion`
  for GCP IAP or `cf-access-jwt-assertion` for Cloudflare Access). Runtara API
  keys (`Authorization: Bearer rt_*`) continue to work via the API-key path.
  In split-role deployments (`RUNTARA_ROLE=api` and `engine`), set the same
  header on both processes.
- `OAUTH2_TRUST_JWT_EMAIL`, optional (`true`/`1`): trust the verified JWT's
  `email` claim when accepting invitations instead of calling the issuer's OIDC
  `userinfo` endpoint. With a custom `OAUTH2_TOKEN_HEADER` (such as GCP IAP or
  Cloudflare Access, whose JWTs omit `email_verified`), an absent
  `email_verified` claim is accepted while explicit `email_verified: false` is
  refused; with standard `Authorization` OIDC, `email_verified: true` is still
  required. Without this flag, invitations are disabled when a custom
  `OAUTH2_TOKEN_HEADER` is configured and members are seated with
  `runtara-server members add`.

The JWKS cache accepts RSA (`RS256`, `RS384`, `RS512`) and EC (`ES256` / P-256,
`ES384` / P-384) signature keys and enforces each JWK's own algorithm.

The token needs only `iss`, `sub` and `exp`, plus `aud` when an audience is
configured. A token never carries a tenant or a role. `email`, `name` and
`jti` are read when present, either plainly or under the
`https://runtara.io/` namespace.

A request names its tenant in its path (`/api/runtime/{tenant}/…`). If it
names none, it acts for the primary tenant (`TENANT_ID`). A tenant this
process does not serve is refused. The served tenants are the server
database's `tenants`, kept with `runtara-server tenants list|add|remove`; a
running server follows the table within seconds, so a tenant added is served
and one removed is refused, with no restart. On an empty table the first
start adds `TENANT_ID`, which must stay among them: `tenants remove` refuses
it.

## Who belongs

A tenant's members are its `workspace_members` rows. Each row holds a subject
(`user_id`), an email, a name and a role. Under `oidc`, every request reads
the caller's row in the requested tenant:

- No row, or a removed one, is refused with `403 NOT_A_MEMBER`.
- An API key acts as the user who issued it, with that user's current role.
  Demoting or removing the user does the same to every key they issued.

Only the engine writes members and invitations. The API role may read them,
and may place members in spaces (`scripts/roles/api-database-role.sql`).
Signing in seats nobody. People become members in one of these ways:

- **An invitation:** `POST /api/runtime/{t}/people/invitations` with
  `{emails, role, spaceId?}`, by an owner or admin.
  - The answer holds each invitation's link:
    `{RUNTARA_UI_PUBLIC_URL}/invitations/accept?tenant=T&token=…`.
  - Only the token's SHA-256 is kept, so the link is shown only in this
    answer.
  - With `RUNTARA_SMTP_URL` and `RUNTARA_MAIL_FROM` set, the link is also
    emailed.
- **Accepting:** `POST /api/runtime/{t}/invitations/accept` with `{token}`,
  by any signed-in caller. The engine asks the caller's identity provider for
  their email (`userinfo`, with the token they presented). The invitation is
  accepted only if:
  - that email is verified;
  - it is the email the invitation was sent to;
  - the invitation is within its 7 days;
  - the invitation was not accepted before;
  - whoever invited may still grant the role.

  Accepting never lowers an existing role.
- **The commands**, as the platform:
  - `runtara-server invite --tenant T --email E [--role R]` prints the link
    once. This is how a self-hosted install gets its first owner.
  - `runtara-server members add --tenant T --subject S --email E [--role R]`
    seats a subject that is already known.

Managing people requires `user_management:access`, which owners and admins
have:

| Route | What it does |
|---|---|
| `PATCH /api/runtime/{t}/people/{userId}` with `{role}` | Changes a member's role. |
| `DELETE /api/runtime/{t}/people/{userId}` | Removes a member: their row is kept, marked removed, and every key they issued is revoked. |
| `DELETE /api/runtime/{t}/people/invitations/{id}` | Withdraws an open invitation. |

The rules for these routes:

- An admin can neither change an owner nor make one.
- A tenant always keeps at least one owner.
- Every change is recorded in `audit_events`. The event types are
  `invitation.create`, `invitation.revoke`, `member.add`,
  `member.role_change`, `member.remove` and `member.leave`.

Any member may leave a tenant with `POST /api/runtime/{t}/people/leave`, which
needs no permission. Leaving works like removal: the row is kept, marked
removed, and the member's keys are revoked. The tenant's last owner cannot
leave.

`GET /api/runtime/{t}/people` lists a tenant's members and open invitations,
and any member may read it. `GET /api/runtime/me/tenants` lists the tenants
the caller belongs to, with each tenant's name and the caller's role there.
The console's tenant picker uses it.

## Roles

| Role | What it may do |
|---|---|
| `owner`, `admin` | Everything. |
| `member` | Reads; creates and runs everything; edits any workflow. It deletes only the workflows and triggers it made. |
| `viewer` | Reads only. |

The map is `authz::Role::grants`, served at `GET /api/runtime/permissions`.
`GET /api/runtime/me` reports the caller's own role and permissions. An API
key may be narrowed further by its scope.

## Tenant status

Where a provisioning plane keeps a tenant's state
(`RUNTARA_AUTH_TENANT_STATUS=required`), a tenant is served only while its
record `runtara:tenant_status:{tenant}` in Valkey says `ready`. The tenant
picker offers only ready tenants.
