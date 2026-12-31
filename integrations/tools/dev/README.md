# runtara-dev

Develops a connection type and its agent end to end, without a runtara
server: a connection is saved with its secrets sealed, the agent runs on a
runner, and seal sends its requests to the vendor (or a stand-in for the
vendor's API), as a runtara engine does.

What it runs is runtara's own code, not a copy of it: runtara's schema (its
server's migrations), seal, the connection types of the components
(declared in `connections/` and by agents), the host's outbound service
(`runtara_environment::outbound_http`: the base URL a request is pinned to,
the secret seal attaches or the request it signs) and a test runner with
real `runtara-run` guests.

## Setup

1. runtara beside this repository (`../runtara`, at the commit
   `RUNTARA_REV` names, or at the change you are making to both), with its
   components and its guest process built:

   ```sh
   (cd ../runtara && scripts/build-agent-components.sh && cargo build -p runtara-run)
   ```

2. The components runtara-dev runs, this repository's beside runtara's
   (again after changing an agent or a declaration):

   ```sh
   scripts/dev-components.sh
   ```

3. Docker: the connections are kept in a PostgreSQL container
   (`runtara-integrations-dev-postgres`, with a volume of the same name),
   and seal's key in `.runtara-dev/seal.key`. Both outlive a run;
   `runtara-dev reset` forgets them.

## Use

```sh
alias runtara-dev='cargo run -q -p runtara-dev --'

# A connection, its secret read from an environment variable (never typed
# on the command line, never printed):
STRIPE_KEY=sk_test_… runtara-dev connect stripe_api_key --title "Stripe test" \
  --secret secret_key=STRIPE_KEY
runtara-dev connections

# A capability, against Stripe:
runtara-dev call stripe list-customers --connection <id> --input '{"limit": 3}'

# A capability that needs no connection:
runtara-dev call utils country-name-to-iso-code --input '{"country_name": "Germany"}'

# A stand-in for a type's provider (a mock on this machine: its API, token
# endpoint and authorization page), instead of the vendor:
runtara-dev --stand-in stripe_api_key=http://127.0.0.1:8080 call stripe list-customers --connection <id>
```

Fields that are no secret go with `--param name=value` (JSON if it parses
as JSON).

### OAuth

A type that takes OAuth (`xero_oauth`, `quickbooks_online`,
`zoho_crm_oauth`, `hubspot_oauth`, `dropbox_oauth`, `ebay_oauth`, or the generic
`http_oauth2_authorization_code`) is connected with `authorize`, with an app
of your own at the provider:

1. Register `http://localhost:8765/callback` as the app's redirect URI
   (`--port` picks another port). eBay sends the browser to its RuName's
   Auth Accepted URL instead: set that to the same address (if eBay takes
   a plain-HTTP localhost one for your keyset), and pass the RuName as
   `--param ru_name=…`.
2. Run:

   ```sh
   XERO_SECRET=… runtara-dev authorize xero_oauth --title "Xero demo" \
     --param client_id=… --secret client_secret=XERO_SECRET
   ```

   The connection is saved with the client secret sealed, the browser
   opens at the provider (`--no-browser` prints the URL only), and the
   callback is taken on localhost. The code is exchanged through seal, the
   type's hooks run on the runner (Xero's and Zoho's find the organisation
   the authorization is for), and the tokens are stored sealed. It prints
   the connection's id; a token that expires is refreshed through seal when
   a call needs it.

Type-specific fields go as `--param` too: `environment=sandbox` (QuickBooks,
eBay), `data_center=eu` (Zoho), `scopes="…"`.

## In tests

`runtara_dev::Harness` is the same, for a test: `Harness::start` with a
database (`postgres::Postgres::throwaway()`), a key, the components and any
stand-ins; then `connect` and `call`. `tests/stand_in.rs` runs the Stripe
agent against a stand-in for Stripe's API and checks the key seal attached;
`tests/oauth.rs` authorizes a connection against a mock OAuth provider (the
browser's redirect followed to the callback, the code exchanged through
seal) and calls its API with the access token seal attaches;
`tests/vendors.rs` authorizes each OAuth type here (Xero, QuickBooks, HubSpot,
Zoho CRM, Dropbox, eBay) against a mock of its provider, a stand-in for all
its hosts, the type's hooks included:

```sh
cargo test -p runtara-dev -- --ignored
```

## Not yet

- A workflow in Runtara Lisp, rather than one capability.
