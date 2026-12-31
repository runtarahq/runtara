# Twenty

Hand-written: Twenty's REST spec is generated per workspace from its
objects, so the agent takes an object by its plural API name (`people`,
`companies`, `opportunities`, `notes`, `tasks`, or a workspace's own) and
works on any of them:

| Capability | Request |
|---|---|
| `list-records` | `GET /rest/{object}`: `filter`, `order_by`, `limit`, `starting_after` (the last page's `end_cursor`), `depth` |
| `get-record` | `GET /rest/{object}/{id}` |
| `create-record` | `POST /rest/{object}`; `upsert` updates the record with the same unique field (an email, a domain) |
| `create-records` | `POST /rest/batch/{object}`, with `upsert` likewise |
| `update-record` | `PATCH /rest/{object}/{id}` |
| `delete-record` | `DELETE /rest/{object}/{id}` (a soft delete) |

Errors: `TWENTY_INVALID_CREDENTIALS` (401), `TWENTY_PERMISSION_DENIED`
(403), `TWENTY_NOT_FOUND` (404), `TWENTY_DUPLICATE` (a unique field taken),
`TWENTY_VALIDATION_ERROR` (any other refusal, with Twenty's message),
`TWENTY_RATE_LIMITED` and `TWENTY_SERVER_ERROR` (transient).

## Connection: `twenty_api_key`

- **API URL**: `https://api.twenty.com` (the default) or your own server;
  a pasted `/rest/...` address is taken to its root.
- **API Key**: Settings → APIs & Webhooks; it acts with the role it is
  given. Sent as Bearer.
- **Webhook Secret** (optional, for triggers): the webhook's secret.
  Deliveries are checked by `X-Twenty-Webhook-Signature`, the hex
  HMAC-SHA256 of `{X-Twenty-Webhook-Timestamp}:{body}`; the timestamp is in
  milliseconds (`timestampUnit`), and a delivery more than five minutes old
  is refused.

Tried against Twenty v2.70.0 in Docker: every capability through
runtara-dev, and the webhook check against a signature made by Twenty's own
signer.
