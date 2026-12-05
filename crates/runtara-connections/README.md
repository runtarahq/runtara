# runtara-connections

Connection and credential management for Runtara — CRUD, OAuth2, sealed credentials, and rate limiting for SaaS integrations.

## What it is

This crate owns the storage and serving of connection/credential configs used by Runtara integrations. It persists connection metadata and parameters in Postgres, with every secret among them sealed by seal (`sealed`), handles OAuth2 authorization flows, resolves provider auth (including AWS SigV4 signing) for runtime HTTP calls, and tracks rate-limit state in Redis/Valkey.

Two surfaces are exposed: an Axum router bundle (`connections_router`, `oauth_callback_router`) for HTTP mounting, and a `ConnectionsFacade` for in-process use from host code. State is carried by `ConnectionsConfig` / `ConnectionsState`. Credentials are protected by seal alone: the repository stores the parameters as they are, refuses any that hold a secret that is not a seal marker, and refuses to read a row stored in the cipher envelope of releases before seal-only (such a connection is entered again). Multi-tenant isolation is enforced at the repository layer via `TenantId` and explicit `tenant_id` arguments on every facade call.

## Using it standalone

Not a standalone crate — `publish = false`, and it assumes the host supplies a `PgPool`, an optional shared `redis::aio::ConnectionManager`, seal (`sealed::ready_from_env`), and an Axum app to mount routers on. The intended pattern is:

```rust
let config = runtara_connections::ConnectionsConfig {
    db_pool, redis_manager, public_base_url, oauth_complete_url, http_client,
    sealed: runtara_connections::sealed::ready_from_env(pool, allowances).await?,
    // ...
};
let facade = Arc::new(runtara_connections::ConnectionsFacade::new(
    runtara_connections::ConnectionsState::from_config(config.clone()),
));
app.merge(runtara_connections::connections_router(config.clone()))
   .merge(runtara_connections::oauth_callback_router(config));
```

The host adds auth middleware and chooses the mount prefix.

## Inside Runtara

- Consumed exclusively by `runtara-server`, which mounts the two routers (`connections_router`, `oauth_callback_router`) and holds an `Arc<ConnectionsFacade>` in `AppState`.
- The facade is pulled into server subsystems for runtime credential resolution: `channels/session.rs`, `api/services/webhook_verification.rs`, and `api/services/agent_testing.rs`.
- Depends on `runtara-dsl` for connection-type metadata (integration ids, auth types, parameter schemas).
- Uses `sqlx` against Postgres for storage, `redis` for rate-limit counters, and seal (`sealed`) for every secret among the parameters.
- Runs in-process inside the native server. WASM connection metadata and resource resolution use `runtara:host/connections` host functions backed directly by `ConnectionsFacade`. Tenant authority comes from the host; ordinary agents receive no raw credentials. MCP receives only tool hints and scope, with URLs and headers held by native egress. The retired internal connection HTTP routes and connection-service URL settings are no longer used.

## License

AGPL-3.0-or-later.
