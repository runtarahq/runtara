# EspoCRM

Hand-written: EspoCRM's spec is generated per instance from its entity
types, so the agent takes an entity type by name (`Account`, `Contact`,
`Lead`, `Opportunity`, `Case`, `Task`, or an instance's own) and works on
any of them:

| Capability | Request |
|---|---|
| `list-records` | `GET /api/v1/{Entity}?searchParams=…`: conditions (`where`), select, order, `maxSize`, `offset` |
| `get-record` | `GET /api/v1/{Entity}/{id}` |
| `create-record` | `POST /api/v1/{Entity}`; a duplicate is refused as `ESPOCRM_DUPLICATE` with the ids found, unless `skip_duplicate_check` |
| `update-record` | `PUT /api/v1/{Entity}/{id}` |
| `delete-record` | `DELETE /api/v1/{Entity}/{id}` |
| `list-related` | `GET /api/v1/{Entity}/{id}/{link}` |
| `link-records`, `unlink-records` | `POST` / `DELETE /api/v1/{Entity}/{id}/{link}` |
| `post-note` | A note in a record's stream |

Errors carry EspoCRM's reason (its `X-Status-Reason`):
`ESPOCRM_INVALID_CREDENTIALS`, `ESPOCRM_PERMISSION_DENIED` (the API user's
role), `ESPOCRM_NOT_FOUND`, `ESPOCRM_DUPLICATE`, `ESPOCRM_VALIDATION_ERROR`,
and transient `ESPOCRM_RATE_LIMITED` and `ESPOCRM_SERVER_ERROR`.

## Connection: `espocrm_api_key`

- **EspoCRM URL**: the instance's address (with its path if served under
  one); a pasted page or API address is taken to it.
- **API Key**: an API user's (Administration → API Users, authentication
  method API Key); its role decides what the steps may read and change.
  Sent as `X-Api-Key`.
- **Webhook Secret** (optional, for triggers): the webhook's secret key
  (Administration → Webhooks, or the API user creating one, if its role
  allows webhooks). EspoCRM's `Signature` header is
  base64(`{webhook id}:{hex HMAC-SHA256 of the body}`), which the
  declaration reads with `wrapped`. EspoCRM sends webhooks in batches from a
  scheduled job (every two minutes by default), so a trigger is not
  immediate; a self-hosted instance delivers to a private address only if
  it is in `webhookAllowedAddressList`.

Tried against EspoCRM 10.1.6 in Docker through runtara-dev: every
capability and the errors; and a real webhook delivery, whose signature the
declared check accepts.
