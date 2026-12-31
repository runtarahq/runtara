# ERPNext

ERPNext and other Frappe sites (v15, v16), through the REST API. DocTypes are
each site's, custom ones included, so the capabilities take a DocType by name:

| Capability | What |
|---|---|
| `list-documents` | documents by `filters` / `or_filters`, with `fields`, `order_by`, `limit`, `offset` |
| `get-document` | a document by name, child tables included |
| `create-document` | a document; `submit: true` submits it as it is created |
| `update-document` | set fields of a document |
| `submit-document` | submit a draft (`docstatus` 0 → 1) |
| `cancel-document` | cancel a submitted document (`frappe.client.cancel`) |
| `delete-document` | delete a draft or cancelled document |
| `call-method` | any whitelisted method, e.g. `erpnext.selling.doctype.sales_order.sales_order.make_sales_invoice` (`read_only` calls it with GET) |

Order to cash: `create-document` a Sales Order with `submit`, `call-method`
`make_sales_invoice` with its name, `create-document` the returned Sales
Invoice with `submit`, `call-method`
`erpnext.accounts.doctype.payment_entry.payment_entry.get_payment_entry`
(`dt`, `dn`), and `create-document` that Payment Entry with `submit`.

Errors: `ERPNEXT_INVALID_CREDENTIALS`, `ERPNEXT_PERMISSION_DENIED`,
`ERPNEXT_NOT_FOUND`, `ERPNEXT_DUPLICATE`, `ERPNEXT_VALIDATION_ERROR` (the
site's message, as plain text), `ERPNEXT_RATE_LIMITED` and
`ERPNEXT_SERVER_ERROR` (transient).

## Connection: `erpnext_api_key`

- **Site URL**: `https://mycompany.frappe.cloud` or your own; a pasted desk
  address (`/app/…`) is taken to its root.
- **API Key** and **API Secret**: User → Settings → API Access → Generate
  Keys. Sent as HTTP Basic (key as user name, secret sealed as password),
  which Frappe takes as it takes `Authorization: token key:secret`.
- **Webhook Secret** (optional, for triggers): a site Webhook's secret
  (Webhook → Security). Deliveries are checked by
  `X-Frappe-Webhook-Signature`, the base64 HMAC-SHA256 of the body.
