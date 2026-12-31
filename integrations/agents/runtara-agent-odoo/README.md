# Odoo

Odoo 19 and later, through its External JSON-2 API
(`POST /json/2/<model>/<method>`). Odoo has no static spec of its models
(each database's are its installed modules'), so the capabilities are the
ORM's, for any model:

| Capability | What |
|---|---|
| `search-read` | records a domain matches, with the fields asked for |
| `search-count` | how many records a domain matches |
| `read` | records by id |
| `fields-get` | a model's fields, as this database has them |
| `create` | new records; their ids |
| `write` | set fields of records |
| `unlink` | delete records |
| `call-method` | any public method of a model, its arguments by name (`action_confirm`) |

Errors a workflow can act on: `ODOO_INVALID_API_KEY` (the key is wrong or
expired), `ODOO_ACCESS_DENIED`, `ODOO_RECORD_NOT_FOUND`,
`ODOO_VALIDATION_ERROR` (Odoo refused the values), `ODOO_NOT_FOUND` (no such
model or method), `ODOO_RATE_LIMITED` and `ODOO_SERVER_ERROR` (transient).

## Connection: `odoo_api_key`

- **Odoo URL**: `https://mycompany.odoo.com`, or a company's own server. A
  pasted address with `/odoo/…` is taken to its root.
- **Database**: sent as `X-Odoo-Database`.
- **API key**: of the user steps act as (best a dedicated one), from
  Preferences → Account Security → New API Key; sealed, sent as
  `Authorization: Bearer`. Odoo lets a key last at most three months.

On Odoo Online the external API needs a Custom plan. Odoo 18 and earlier
(XML-RPC / JSON-RPC only) are not supported.

## Trying it

With `runtara-dev` (`tools/dev/README.md`), against any Odoo 19:

```sh
ODOO_KEY=… runtara-dev connect odoo_api_key --title Odoo \
  --param url=https://mycompany.odoo.com --param database=mycompany --secret api_key=ODOO_KEY
runtara-dev call odoo search-read --connection <id> \
  --input '{"model": "res.partner", "domain": [["is_company", "=", true]], "fields": ["name"], "limit": 5}'
```
