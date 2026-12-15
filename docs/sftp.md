# SFTP support (Option A + Option B follow-up)

Status: implemented (Option A inline SFTP + Option B host-side streaming SFTP ↔ Storage transfers + SSRF-guarded `POST /api/runtime/connections/ssh-keyscan` + console host-key scan UX). Live OpenSSH / S3 Docker E2E remains optional where Docker is available.

`seal` already supports SSH/SFTP (`connect_ssh` with `SshChannel::Sftp`,
pinned `host_keys`, `ssh_key` / `ssh_password` policies, and `russh-sftp`
integration tests in `seal/crates/seal/tests/ssh.rs`). This document plans how
to expose SFTP in Runtara following the same host-mediated architecture as
PostgreSQL (`runtara-database` + `/v1/database` + `runtara-agent-postgres`),
using bounded inline transfers first (**Option A**) and adding host-side
streaming `SFTP ↔ Storage` transfers as a clean follow-up (**Option B**),
while leaving room for `ssh exec` next.

---

## Architecture & Trust Boundaries

SFTP is a non-HTTP, stateful binary protocol. WASM workflow guests never open
TCP sockets and never see SSH keys or passwords:

```
WASM Guest (runtara-agent-sftp)
   │  POST /v1/connections/{connection_id}/sftp  (Workflow API, run-scoped bearer)
   ▼
ApiLaunches::sftp (crates/runtara-component-host/src/api_launches.rs)
   │  1. check_connection_permission(slot, connection_id)   ← RunPermissions guard (primary + Option B storage)
   │  2. verify integration_id == "sftp"
   ▼
SftpHost (crates/runtara-server → crates/runtara-sftp)
   │  3. resolve connection + enforce base_path confinement + rate/concurrency limits
   │  4. SealedCredentials::connect_ssh(..., SshChannel::Sftp)
   ▼
seal (in-process / unix / mTLS)
   │  5. dial host:port, verify pinned host_keys, authenticate with sealed key/password,
   │     open `sftp` subsystem, return authenticated AsyncRead + AsyncWrite stream
   ▼
russh_sftp::client::SftpSession (in crates/runtara-sftp)
```

### Separation from future `ssh` (`SshChannel::Exec`)

Keep `sftp` and future `ssh` as **separate platform connection types**:

- `sftp` connections are only accepted by `/v1/sftp/*`, which **always** opens
  `SshChannel::Sftp` and enforces `base_path` confinement.
- A future `ssh` connection type will be accepted by `/v1/ssh/exec`
  (`SshChannel::Exec`), with explicit opt-in and command policies.
- Keeping the `integration_id`s distinct ensures an SFTP connection can never
  be escalated into arbitrary remote command execution by a workflow or AI
  agent (and `seal` itself delegates channel/command boundaries to the caller
  and remote `sshd`).
- Both types share `SealedCredentials::connect_ssh`, the host-key scan helper,
  and the SSH credential policy builders.

---

## Option A — Bounded Inline SFTP (v1)

### 1. Prerequisite: Bump `seal` & `seal-wasm`

- Update `seal-*` git rev in `crates/runtara-connections/Cargo.toml` from
  `825efe61` to `v0.4.0`+ (includes `feat/ssh-format` + post-quantum HPKE v2).
- Update `seal-wasm` in `runtara-frontend/package.json` to the matching release
  so browser-sealed envelopes remain compatible with the updated `seal` broker.
- Verify existing `runtara-connections` sealed tests and `e2e/sealed_connection.py`
  with the bumped `seal` revision.

### 2. `sftp` Platform Connection Type (`crates/runtara-connections`)

Register `sftp` as a compiled platform connection type (per `AGENTS.md`, like
`postgres`):

- **Parameters (`extractors/connection_types.rs` + `static_registry.rs`):**
  - `host: String` (required, lowercase hostname/IP, no scheme/whitespace)
  - `port: u16` (default `22`, `1..=65535`)
  - `username: String` (required, non-empty, no control chars)
  - `host_keys: Vec<String>` (required, non-empty; OpenSSH public key lines
    validated with `seal_format::policy::SshHostKey::new`, e.g.
    `ssh-ed25519 AAAA...`)
  - `base_path: Option<String>` (optional absolute remote root directory, e.g.
    `/incoming`; when set, all SFTP paths are confined under it)
  - `auth_method: "private_key" | "password"` (required)
  - `private_key: Option<String>` (sealed; required when `auth_method == "private_key"`)
  - `password: Option<String>` (sealed; required when `auth_method == "password"`)

> **Important `seal` constraint on private keys:** `seal-broker` explicitly
> refuses passphrase-encrypted SSH private keys (`crates/seal-broker/src/ssh/key.rs`),
> because `seal` encrypts the key under the tenant KMS envelope itself. The
> connection form and validation error should state clearly that an unencrypted
> OpenSSH private key (ed25519 / ecdsa / rsa) is required when using key auth.

- **Sealed policy (`sealed/policy.rs` + `SEALABLE_TYPES`):**
  - Build policies with `seal_format::policy::builder::{ssh_key, ssh_password}`:
    - `auth_method == "private_key"` → `private_key` sealed with
      `destination: { scheme: "ssh", host, port, user: { literal: username }, host_keys }`,
      `inject: { ssh_key: {} }`.
    - `auth_method == "password"` → `password` sealed with the same
      destination and `inject: { ssh_password: {} }`.
  - Refuse saving if `auth_method` does not match the supplied sealed field, or
    if both secrets are supplied, or if `host_keys` is empty/duplicate/invalid.
  - Because `prepare_create` and `prepare_update` derive offer and admission
    policies identically (`service/connections.rs`), neither `private_key` nor
    `password` ever arrives readable at the server.
- **Rate limits & snapshots:**
  - Add an entry in `util/rate_limit_defaults.rs` (or `RATE_LIMIT_OPT_OUT` if
    SFTP servers have tenant-specific limits; default conservative rate/concurrency
    cap in `runtara-sftp`).
  - Refresh `UPDATE_CONNECTION_FORM_SNAPSHOTS=1 cargo test -p runtara-connections --test form_definition_snapshots`.
- **Client plumbing (`sealed/mod.rs` + `sealed/mode.rs`):**
  - Add `SealedCredentials::connect_ssh(&self, tenant_id, connection_id, sealed, plain, host, port, SshChannel)`
    mirroring `connect_pg` across `InProcess`, `Unix`, and `Mtls` modes.
- **Connection test hook:**
  - Open an `SshChannel::Sftp` session via `connect_ssh`, initialize
    `SftpSession`, and `metadata(base_path.unwrap_or("."))` to prove reachability,
    host-key match, auth, SFTP subsystem availability, and base directory access.

### 3. Host-Key Scan Endpoint (TOFU with Explicit User Confirmation)

Users shouldn’t have to shell out to `ssh-keyscan` manually, and the platform
must never auto-trust host keys silently at runtime.

- **Route:** `POST /api/runtime/connections/ssh-keyscan`
  - Permission: `ConnectionCreate` or `ConnectionUpdate` (`middleware/authorization.rs` + `engine/wire.rs`).
  - Served on the **engine** (`Engine::ssh_keyscan` + `wire::SshKeyscan` +
    `RemoteEngine::ssh_keyscan`), never on the API role or intake.
- **Request:** `{ "host": "sftp.partner.com", "port": 22 }`
- **Response:**
  ```json
  {
    "host": "sftp.partner.com",
    "port": 22,
    "keys": [
      {
        "algorithm": "ssh-ed25519",
        "fingerprint": "SHA256:glIkHchXnF8NOiW6NJV0pXCgtV0QzkFSY/sIgTj9Y0k",
        "publicKey": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA..."
      }
    ]
  }
  ```
- **Hardening:**
  - Validate `host` and `port` strictly; enforce the same private-IP / SSRF
    policy `seal` uses (`allow_private_destination` opt-in for dev/test only).
  - Hard connect + handshake timeout (e.g. 5 seconds), aborting right after
    receiving the server’s host key (no auth attempted).
  - Per-tenant rate limit (e.g. 10 scans/minute) to prevent port-scanning abuse.
  - Validate every returned key through `SshHostKey::new` and return
    `key.fingerprint()` (`SHA256:...`).
- **Console UX (`runtara-frontend`):**
  - On the `sftp` connection form, provide a **"Fetch host key"** button next to
    `Host keys` that calls `ssh-keyscan`, displays the server’s algorithm and
    `SHA256:` fingerprint for the user to verify out-of-band, and lets them
    click **"Trust this host key"** to populate `host_keys` before saving.

### 4. Contract & Host Executor Crates

Mirror `runtara-database-contract` and `runtara-database`:

- **`crates/runtara-sftp-contract`:**
  - `SftpOperation` request/response types:
    - `ListRequest { path, max_entries }` → `ListResponse { entries: Vec<SftpEntry>, truncated: bool }`
    - `StatRequest { path }` → `SftpEntry { name, path, kind, size_bytes, modified_at, permissions }`
    - `ReadRequest { path, offset: Option<u64>, max_bytes: Option<u64> }` → `ReadResponse { bytes_base64 / text, size_bytes, total_size_bytes, offset, eof: bool }`
    - `WriteRequest { path, content, mode: Overwrite | Append | CreateNew, create_parents: bool }` → `WriteResponse { path, bytes_written }`
    - `MkdirRequest { path, recursive: bool }` → `MkdirResponse { path }`
    - `RenameRequest { from, to, overwrite: bool }` → `RenameResponse { from, to }`
    - `DeleteRequest { path, recursive: bool }` → `DeleteResponse { deleted: bool }`
  - Structured `SftpError` with stable codes (`NOT_FOUND`, `PERMISSION_DENIED`,
    `ALREADY_EXISTS`, `PATH_OUTSIDE_BASE`, `FILE_TOO_LARGE`, `CONNECTION_DENIED`,
    `HOST_KEY_MISMATCH`, `AUTH_FAILED`, `TIMEOUT`, `IO_ERROR`) and retryability.

- **`crates/runtara-sftp`:**
  - Bounded per-tenant concurrency semaphore + per-operation timeout (default 30s,
    configurable up to 120s).
  - **Size caps (Option A):**
    - Default inline read/write cap: **16 MiB** raw bytes (configurable ceiling
      at server level; never exceeds workflow API payload limit).
    - `ReadRequest` with `offset` + `max_bytes` allows bounded range reads and
      explicitly returns `eof` and `total_size_bytes`.
    - Files exceeding the inline cap fail fast with `FILE_TOO_LARGE` (permanent)
      with a clear message pointing to range reads or Option B streaming transfer.
  - **Path confinement:**
    - Reject NUL bytes and empty paths.
    - When `base_path` is set on the connection, resolve lexical segments
      (blocking `..` escapes) and verify canonical remote paths (`canonicalize`
      for existing targets / parent directories) remain inside `base_path`,
      returning `PATH_OUTSIDE_BASE` otherwise.
  - **Session lifecycle:**
    - Start with one short-lived SFTP session per operation (simple, zero stale
      socket bugs, cleanly audited by `seal`); add optional bounded idle pooling
      (keyed by `tenant_id + connection_id + updated_at`) only if profiling shows
      handshake latency bottlenecks in high-frequency loops.

### 5. Workflow API, `LaunchSlot` Guard & `SftpHost`

- **`crates/runtara-workflow-api`:**
  - Add `/v1/sftp/{list,stat,read,write,mkdir,rename,delete}` (or a single
    `POST /v1/sftp/call` carrying a tagged `SftpRequest`, matching how
    `/v1/database` dispatches typed requests).
- **`crates/runtara-component-host`:**
  - Add `SftpHost` trait (`crates/runtara-component-host/src/sftp_host.rs`).
  - Route `/v1/sftp/*` in `ApiLaunches` (`api_launches.rs`) through the **same**
    `check_connection_permission(slot, &connection_id)` guard as
    `describe_connection`, `http`, `http_streamed`, `sql`, and `presign`.
  - Refusals return `CONNECTION_DENIED` (HTTP 403, permanent), audited under
    `runtara::run_permissions` and surfaced cleanly by the console UI.
- **`crates/runtara-server`:**
  - Implement `ServerSftpHost` inside `tenant_scope::scoped(tenant_id, ...)`
    verifying `connection.integration_id == "sftp"` and delegating to
    `runtara-sftp` + `SealedCredentials::connect_ssh`.
  - Wire through `HostServices`, `ProviderRunner`, `EmbeddedRuntara`, and
    `server.rs` (engine role only — never API or intake).

### 6. Built-in WASM Agent (`crates/agents/runtara-agent-sftp`)

- Platform agent under `crates/agents/runtara-agent-sftp` (registered in
  `crates/runtara-agent-bundle-emit`, built by `scripts/build-agent-components.sh`).
- Capabilities (module `sftp`, connection required `["sftp"]`):
  - `list` — list directory entries (idempotent, read-only)
  - `stat` — inspect file/directory metadata (idempotent, read-only)
  - `read` — download file content (base64 or UTF-8 `as_text`, optional `offset`/`max_bytes`; idempotent, read-only)
  - `write` — upload file content (base64 or UTF-8 text, overwrite/append/create_new; side-effecting)
  - `mkdir` — create directory (side-effecting)
  - `rename` — move/rename file or directory (side-effecting)
  - `delete` — delete file or directory (side-effecting)
- Maps `CONNECTION_DENIED` → permanent `SFTP_CONNECTION_DENIED`,
  `PATH_OUTSIDE_BASE` / `FILE_TOO_LARGE` / `NOT_FOUND` / `AUTH_FAILED` /
  `HOST_KEY_MISMATCH` → permanent errors; `TIMEOUT` / `IO_ERROR` → transient.

### 7. Option A Verification Plan

- Unit tests in `runtara-connections` (SSH policy generation for key & password,
  missing/invalid `host_keys`, passphrase rejection messaging, form snapshots).
- Unit tests in `runtara-sftp` (path normalization & `base_path` escape blocking,
  size cap enforcement, error classification).
- `api_launches.rs` test proving `RunPermissions.connections` blocks disallowed
  SFTP connections with `CONNECTION_DENIED` before `SftpHost` is invoked.
- Docker-backed integration test against OpenSSH (same `OpensshSetup` pattern as
  `seal/crates/seal/tests/ssh.rs`): keyscan → seal key/password → list/write/read/range-read/rename/delete → base_path escape refused.
- `scripts/build-agent-components.sh` + `runtara-test-runner` capability tests
  for `runtara-agent-sftp`.

---

## Option B Follow-Up — Host-Side Streaming `SFTP ↔ Storage` Transfers

Once Option A is shipped and proven, add large-file transfers (100 MiB to
multi-GiB) **without** introducing a platform blob store or pushing file bytes
through WASM memory or Postgres checkpoints.

### How It Works

Two host-mediated transfer operations on `SftpHost` / `runtara-agent-sftp`:

1. **`sftp/transfer-to-storage`**
   - Inputs:
     - Step connection: SFTP connection (`connection_id`)
     - `source_path`: remote SFTP file path
     - `storage_connection_id`: tenant’s S3-compatible or Azure Blob Storage connection ID
     - `bucket` / `container` and `key` / `blob_name`
     - Optional `content_type`, `max_bytes` (default server ceiling, e.g. 5 GiB)
   - Host execution:
     1. **`LaunchSlot` checks `RunPermissions.connections` on BOTH** the SFTP
        `connection_id` **and** `storage_connection_id` before any network I/O.
     2. Verifies `storage_connection_id` belongs to the same tenant and is a
        supported storage type (`s3_storage` / `azure_blob_storage`).
     3. Streams directly on the engine host:
        - Opens SFTP read stream via `seal::connect_ssh(..., SshChannel::Sftp)`.
        - Streams chunks (e.g. 5–8 MiB part buffer for S3 multipart upload /
          Azure Put Block + Put Block List, or single PUT for smaller files)
          through `seal`’s outbound HTTP (`SealedCredentials::send_streamed` or
          multipart part uploads signed by `seal`), computing `sha256` on the fly.
     4. Returns lightweight metadata to the WASM guest:
        `{ "sourcePath", "bucket", "key", "bytesTransferred", "sha256", "etag" }`.

2. **`sftp/transfer-from-storage`**
   - Inputs:
     - Step connection: SFTP connection (`connection_id`)
     - `storage_connection_id`, `bucket` / `container`, `key` / `blob_name`
     - `destination_path`, `mode: Overwrite | CreateNew`, `create_parents`, optional `max_bytes`
   - Host execution:
     1. **`LaunchSlot` checks `RunPermissions.connections` on BOTH** connections.
     2. Opens streamed download from S3/Azure via `seal` (`outbound_http::send_streamed`).
     3. Streams directly into `SftpSession` write handle (64 KiB buffer,
        optionally writing to `<destination>.tmp.<uuid>` + atomic `rename` on
        completion when supported so partial uploads never appear as complete
        files to downstream ERP/EDI watchers!).
     4. Returns `{ "bucket", "key", "destinationPath", "bytesTransferred", "sha256" }`.

### Why Option B Fits Runtara Cleanly

- **Zero guest/checkpoint bloat:** constant host memory regardless of file size;
  checkpoint records store only ~200 bytes of transfer metadata.
- **No new storage infrastructure:** tenants use their own S3/Azure buckets;
  no platform blob store, retention daemon, or cross-tenant disk pressure.
- **Preserves every security invariant:**
  - Neither the SFTP credential nor the S3/Azure credential ever leaves `seal`.
  - `RunPermissions.connections` enforces access to **both** endpoints (and note
    for `"connections": "declared"`: `extract_lisp_connection_ids` should also
    extract literal `storage_connection_id` references if declared, or callers
    explicitly allow both connections in their permission rule).
- **Atomic delivery option:** writing to a temp path + SFTP `rename` avoids
  half-written files on partner SFTP dropboxes.

### Option B Implementation Order

1. Add `transfer_to_storage` / `transfer_from_storage` to `runtara-sftp-contract`,
   `runtara-workflow-api`, and `SftpHost`.
2. Enforce dual-connection `check_connection_permission` in `ApiLaunches`.
3. Implement S3 multipart + Azure Put Block streaming adapters in `runtara-sftp`
   over `OutboundHttp` (`seal`), with running SHA-256, byte ceiling, and
   temp-file-then-rename option.
4. Expose `sftp/transfer-to-storage` and `sftp/transfer-from-storage` in
   `runtara-agent-sftp`.
5. Add integration test streaming a multi-part file (>10 MiB) between OpenSSH
   and a local S3 mock (MinIO/RustFS) verifying zero guest buffering, SHA-256
   match, and dual-connection `RunPermissions` enforcement.

---

## Order of Work

1. **Bump `seal` (`v0.4.0+`) & `seal-wasm`** and verify existing sealed tests.
2. **Add `sftp` connection type + `SealedCredentials::connect_ssh` + `ssh-keyscan`**
   (backend + console form keyscan UX).
3. **Add `runtara-sftp-contract` + `runtara-sftp`** (Option A bounded inline ops,
   `base_path` confinement, OpenSSH integration tests).
4. **Wire `/v1/sftp/*`, `SftpHost`, and `LaunchSlot` permission guard**.
5. **Add `runtara-agent-sftp`** and register in `runtara-agent-bundle-emit`.
6. **Follow-up (Option B):** dual-connection host-side streaming
   `transfer-to-storage` and `transfer-from-storage`.
7. **Next after SFTP:** `ssh` connection type + `/v1/ssh/exec` (`SshChannel::Exec`)
   reusing `connect_ssh` and `ssh-keyscan`.
