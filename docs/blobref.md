# `BlobRef` Architecture Design & Phased Implementation Plan

Status: implemented across Phases 1–5 in `runtara` core (sibling repository contracts for `runtara-compiler`, `runtara-integrations`, and `runtara-frontend` remain documented below).

This document designs end-to-end **`BlobRef`** support for Runtara: opaque, tenant-scoped references to binary objects (PDFs, scans, images, CSVs, archives, webhook attachments) stored outside workflow checkpoints, debug events, and WASM linear memory, paired with zero-copy host-mediated streaming that generalizes [`docs/sftp.md`](./sftp.md) Option B.

---

## 1. Problem Statement & Grounded Codebase Ceilings (R1)

### 1.1 The Document, PDF, and Scan Processing Problem

Real-world document workflows—receiving a 15–50 MB scanned PDF via webhook or SFTP, forwarding it through routing/validation steps, pausing for human-in-the-loop (HITL) approval (`wf/wait-for-signal`), sending it to an LLM or OCR provider, and archiving it to S3 or an ERP—currently hit compounding structural limits in Runtara when binary data travels inline as base64 JSON:

1. **Base64 + JSON DOM amplification inside WASM linear memory**: Encoding a 20 MiB PDF in base64 inflates the string to ~26.7 MiB. Parsing, transforming, and re-serializing that string across Runtara Lisp values (`runtara-lisp-rt`) and agent capability JSON envelopes multiplies heap footprint 3–6× inside `runtara-run`'s single-process WASM sandbox (`DEFAULT_MEMORY_MB = 256` MiB in `crates/runtara-server/src/types.rs`), while CPU-bound encoding/decoding burns against the active launch timeout (`DEFAULT_EXECUTION_TIMEOUT_SECS = 300` s in `crates/runtara-environment/src/execution_timeout.rs`).
2. **Pass-through steps pay full durability & event costs**: Every workflow step that merely forwards a file writes durable checkpoints (`Caps::checkpoint_state_bytes = 16 MiB` in `crates/runtara-workflow-api/src/lib.rs`) and emits `step_debug_start` / `step_debug_end` events (`crates/runtara-lisp-component/src/lib.rs`). While `step_inputs` already truncates individual input strings above `4 KiB` (`MAX_STEP_INPUT_STRING_BYTES`) and total inputs above `32 KiB` (`MAX_STEP_INPUT_BYTES`), `step_debug_end` currently serializes step `outputs` without reference substitution, bloating `checkpoints` and `instance_events` JSONB tables and hitting `EventBudget` (`4 MiB/s`, `32 MiB` burst in `crates/runtara-component-host/src/event_budget.rs`).
3. **Host API & receipt limits block multi-step forwarding**: Calling `/v1/http` hits `OutboundHttpHost::MAX_RESPONSE_BYTES = 8 MiB` (`crates/runtara-component-host/src/outbound_http.rs`), `/v1/instances` (`control/start`, `control/send-signal`) caps inputs at `1 MiB` (`crates/runtara-control-contract/src/lib.rs`), `SetState` caps run state at `64 KiB` (`crates/runtara-core/src/persistence/run_state.rs`), and Workflow API idempotency receipts refuse replay above `256 KiB` (`Caps::receipt_body_bytes`).
4. **Unauthenticated webhook DoS & HITL preview hazards**: Multipart uploads on `POST /api/runtime/events/http/{trigger_id}/{action}` (`crates/runtara-server/src/api/handlers/events.rs`) currently parse and base64-encode every attachment into `trigger_event` JSONB *before* verifying the trigger exists or verifying webhook signatures, and base64-inline payloads cannot be safely or efficiently previewed by HITL reviewers in the console.

Workflow steps that do not inspect file bytes (routers, branches, control fan-out, HITL approvals, S3/SFTP/HTTP bridges) should pass an ~200-byte opaque handle—a **`BlobRef`**—while bytes stream host-side through `seal` and `object_store`.

### 1.2 Verified Codebase Ceilings

Every path, symbol, and constant below was verified directly against the current repository:

| Boundary / Layer | Verified File Path & Symbol | Current Limit / Constant | Verified Behavior & Impact |
|---|---|---|---|
| **HTTP Public API (Authenticated Tenant Routes)** | `crates/runtara-server/src/server.rs` (`TENANT_REQUEST_BODY_LIMIT_BYTES`) | `96 * 1024 * 1024` (**96 MiB**) | `DefaultBodyLimit::max` raised above Axum's 2 MiB default specifically for base64-encoded `SchemaFieldType::File` inputs (`SYN-457`). |
| **Engine ↔ API Wire (Operations & Served)** | `crates/runtara-server/src/engine/listener.rs` (`OPERATION_LIMIT`)<br>`crates/runtara-server/src/engine/remote.rs` (`HANDED_OVER_LIMIT`, `ANSWER_LIMIT`, `ORDINARY`, `HELD`) | `OPERATION_LIMIT`: **96 MiB**<br>`HANDED_OVER_LIMIT`: **96 MiB**<br>`ANSWER_LIMIT`: **256 MiB**<br>Timeouts: `60 s` / `15 min` | `RemoteEngine::try_ask` and `handed_over` buffer request bodies as `Bytes` (`http_body_util::Full::new`) before mTLS `Transport::send`. `Served` responses return streaming `axum::body::Body`. |
| **Public Unauthenticated Webhook Ingest** | `crates/runtara-server/src/api/handlers/events.rs` (`DEFAULT_WEBHOOK_MAX_BODY_BYTES`, `webhook_max_body_bytes`, `parse_multipart`)<br>`crates/runtara-server/src/server.rs` | `10 * 1024 * 1024` (**10 MiB**, overridable via `WEBHOOK_MAX_BODY_BYTES`) | `parse_multipart` buffers parts and base64-encodes files into `{filename, content_type, data, size}` inside `TriggerEvent` JSONB (+33% inflation), and runs before trigger lookup / `webhook_verification::ByTrigger`. |
| **Workflow API Guest ↔ Host (`/v1/*`)** | `crates/runtara-workflow-api/src/lib.rs` (`Caps::default()`) | `request_body_bytes`: **16 MiB**<br>`response_body_bytes`: **16 MiB**<br>`checkpoint_state_bytes`: **16 MiB**<br>`continuation_bytes`: **64 KiB**<br>`event_batch_bytes`: **1 MiB** (`1,000` lines)<br>`metadata_header_bytes`: **32 KiB**<br>`receipt_body_bytes`: **256 KiB** | Enforced on `http://api.runtara.internal/v1/*` (`runtara-workflow-api/src/server.rs`). Any idempotent call whose response exceeds **256 KiB** cannot store a receipt body; retry fails with `not-replayable`. |
| **Outbound HTTP Proxy (Host ↔ External)** | `crates/runtara-component-host/src/outbound_http.rs`<br>`crates/runtara-connections/src/sealed/mod.rs` (`REQUEST_DEADLINE`) | `MAX_REQUEST_BYTES`: **64 MiB**<br>`MAX_RESPONSE_BYTES`: **8 MiB**<br>`DEFAULT_TIMEOUT`: **30 s**, `MAX_TIMEOUT`: **120 s**<br>`StreamLimits`: first byte **60 s**, stall **30 s**, total **10 min**<br>`REQUEST_DEADLINE`: **120 s** | `send_bounded` buffers full response up to **8 MiB** (`HTTP_TOO_LARGE`). `send_streamed` caps buffered `response_limit` at `MAX_RESPONSE_BYTES` (**8 MiB**) unless invoked host-side with a streaming sink. |
| **Postgres Agent / `/v1/database`** | `crates/runtara-database-contract/src/lib.rs` | `MAX_REQUEST_BYTES`: **64 MiB**<br>`MAX_RESPONSE_BYTES`: **8 MiB**<br>`MAX_BATCH_STATEMENTS`: **1,000** | Result sets exceeding **8 MiB** fail with `DATABASE_RESULT_TOO_LARGE`; SQL is not a binary blob store. |
| **Control Service (`/v1/instances`)** | `crates/runtara-control-contract/src/lib.rs` | `MAX_INPUT_BYTES`: **1 MiB** (`start` inputs, `send-signal` payload)<br>`MAX_RESPONSE_BYTES`: **4 MiB**<br>`GET_OUTPUT_INLINE_BYTES`: **1 MiB**<br>`GET_ERROR_INLINE_BYTES`: **64 KiB**<br>`CALL_TIME_LIMIT_MS`: **90,000 ms** | Passing raw 10 MiB+ files into `control/start` or `control/send-signal` fails immediately with `CONTROL_TOO_LARGE`. |
| **SFTP Option A vs Option B** | `crates/runtara-sftp-contract/src/lib.rs`<br>`crates/runtara-sftp/src/transfer.rs`<br>`crates/runtara-server/src/api/services/sftp_host.rs` | Option A `DEFAULT_MAX_INLINE_BYTES`: **16 MiB** (`MAX_REQUEST/RESPONSE_BYTES`: **32 MiB**)<br>Option B `DEFAULT_MAX_TRANSFER_BYTES`: **5 GiB** (`STREAM_BUFFER_BYTES`: **64 KiB**, `DEFAULT_TRANSFER_TIMEOUT`: **600 s**)<br>`S3_MULTIPART_PART_SIZE`: **5 MiB**<br>`MAX_CONCURRENT_SFTP_PER_TENANT`: **8** | Option A fails >16 MiB with `FILE_TOO_LARGE`. Option B streams directly between `SftpSession` and `StorageTransferBackend` (`S3UploadSink` / `BodyAsyncRead`), computing SHA-256 on the fly with zero guest memory use. |
| **S3 Storage Agent (`runtara-agent-s3-storage`)** | `crates/agents/runtara-agent-s3-storage/src/lib.rs` (`MAX_UPLOAD_SIZE`, `S3_TIMEOUT`) | `MAX_UPLOAD_SIZE`: **50 MiB** (constant), `S3_TIMEOUT`: **60 s** | Because the agent runs in WASM over `/v1/http`, uploads are practically capped at `Caps::request_body_bytes` (**16 MiB**) and downloads at `OutboundHttpHost::MAX_RESPONSE_BYTES` (**8 MiB**). |
| **Step Debug Events & Budget** | `crates/runtara-lisp-component/src/lib.rs` (`mod step_inputs`, `group_exit`)<br>`crates/runtara-component-host/src/event_budget.rs` (`EventBudget`) | `MAX_STEP_INPUT_BYTES`: **32 KiB**<br>`MAX_STEP_INPUT_STRING_BYTES`: **4 KiB** (`STEP_INPUT_STRING_PREVIEW_CHARS = 256`)<br>`EVENTS_PER_SECOND`: **1,000** (`EVENT_BURST`: **10,000**)<br>`EVENT_BYTES_PER_SECOND`: **4 MiB/s** (`EVENT_BYTE_BURST`: **32 MiB**)<br>`MAX_HOLD`: **10 s** | `step_debug_start` truncates large strings to `{"_truncated": true, ...}`, while `step_debug_end` emits full `outputs`. Large inline outputs exhaust `EventBudget` and bloat `instance_events`. |
| **Run State (`SetState` / `GetState`)** | `crates/runtara-core/src/persistence/run_state.rs` (`MAX_STATE_BYTES`) | `64 * 1024` (**64 KiB** compact JSON per instance) | Stored in `instance_state`; larger merged patches fail with `ValidationError`. |
| **WASM Guest Sandbox, Memory & Timeout** | `crates/runtara-run/src/{lib.rs, sandbox.rs}`<br>`crates/runtara-server/src/types.rs`<br>`crates/runtara-runner-executor/src/lib.rs`<br>`crates/runtara-environment/src/execution_timeout.rs` | `DEFAULT_MEMORY_MB`: **256 MiB**, `MAX_MEMORY_MB`: **65,536 MiB** (`runner-executor` `DEFAULT_MEMORY_BYTES`: **1 GiB**; `Spec::parse`: **64 KiB–4 GiB**)<br>`MAX_COMPONENT_BYTES`: **256 MiB**<br>`DEFAULT_EXECUTION_TIMEOUT_SECS`: **300 s**, `MAX_EXECUTION_TIMEOUT_SECS`: **3,600 s**<br>`RLIMIT_NOFILE`: **64**, `RLIMIT_CORE`: **0** | Linux Landlock `ABI::V6` (all FS & Net denied) + seccomp BPF allowlist (`open`/`socket`/`fork`/`exec` return `EPERM`). Guests only access FD 3 (compiled workflow) and FD 4 (HTTP/2 Unix socketpair for `http://api.runtara.internal`). |
| **Artifact Store (`runtara-artifact-store`)** | `crates/runtara-artifact-store/src/object.rs` (`ObjectArtifactStore`) | `object_store = "0.14"` (`aws-base`, `gcp-base`, `azure-base`, `fs`, `reqwest`, `ring`) | Global content-addressed store (`blobs/sha256/<digest>`, `manifests/<key>`) for compiled workflows/agents (`RUNTARA_ARTIFACT_STORE_URL`). Not tenant-isolated or lifecycle/TTL-scoped for user blobs. |
| **Instance & Event Retention** | `crates/runtara-environment/src/db_cleanup_worker.rs` (`DbCleanupWorkerConfig`)<br>`crates/runtara-server/src/config.rs` | `RUNTARA_DB_CLEANUP_MAX_AGE_DAYS`: **3 days**<br>`RUNTARA_EVENT_DEBUG_RETENTION_HOURS`: **24 hours**<br>`CHECKPOINT_TTL_HOURS`: **48 hours** | Non-terminal instances (including `suspended` HITL waits) are never deleted while live; terminal `control:start` children are pruned in-place or retained until their parent terminates. |

### 1.3 Existing Storage Connections & Presign Primitives

- **Presign Host (`crates/runtara-component-host/src/presign_host.rs`, `crates/runtara-workflow-api/src/connections.rs`)**: `POST /v1/connections/{id}/presign` already exists, enforces `check_connection_permission(slot, &connection_id)` on `LaunchSlot`, and delegates to `SealedCredentials::presign` (`crates/runtara-connections/src/sealed/mod.rs`).
- **Compiled Storage Connections (`crates/runtara-connections/src/extractors/connection_types.rs`, `static_registry.rs`, `crates/runtara-server/src/api/services/sftp_host.rs`)**:
  - `s3_compatible`, `aws_credentials` (`aws_service = "s3"`), and `sftp` are compiled today.
  - **Current gap**: `azure_blob_storage` and `gcs` are **not yet compiled** in `extractors/connection_types.rs` / `static_registry.rs`, and `ServerStorageTransferBackend::resolve_target` (`sftp_host.rs:240-266`) currently accepts only `"s3_compatible"` and `"aws_credentials"`, even though `runtara-dsl/src/declared_connection.rs` already includes `azureSharedKey` injection and `SealedCredentials::presign` documents Azure SAS presigning. Phase 4 closes this gap.
- **Retired `is_default_file_storage` (`crates/runtara-server/migrations/20261214000000_drop_default_file_storage.sql`)**: Intentionally dropped `connection_defaults(default_for = 'object_storage')` and `connection_data_entity.is_default_file_storage` because *"nothing outside a workflow works with a tenant's storage"*. Accordingly, Tier 2 workspace BYO storage uses an explicit workspace `BlobRef` configuration rather than reviving the retired connection-default flag.

---

## 2. Competitor Comparison & Architectural Lessons (R2)

All limits and mechanisms below are verified against primary vendor documentation:

| Platform | Verified Payload / State Limits | Large Payload & Blob Mechanism | Trade-offs & Concrete Lessons for Runtara | Primary Sources |
|---|---|---|---|---|
| **Temporal** | **2 MB** per individual payload (Workflow/Activity input & output); **4 MB** gRPC message & Event History transaction limit (fixed on Temporal Cloud). | **Claim Check pattern** via custom `PayloadCodec` / `DataConverter` offloading to external storage (e.g., S3), paired with a **Codec Server** (external HTTP `/decode` service called by Web UI/CLI). | **Lesson:** Durable execution history must stay free of raw blobs, and UI inspection requires a trusted server-side resolver so storage keys never reach clients.<br>**Trade-off:** Temporal's Codec Server is a separate operator-managed service; Runtara's `engine` already owns `seal` and storage access and can mint short-lived origin-safe preview URLs or proxy streams via `api` directly. | [Temporal Blob Size Limit](https://docs.temporal.io/troubleshooting/blob-size-limit-error), [Claim Check Pattern](https://docs.temporal.io/develop/go/data-encryption#claim-check-pattern), [Codec Server](https://docs.temporal.io/production-deployment/data-encryption) |
| **Trigger.dev** | **3 MB** single trigger payload & per batch item; **10 MB** max task output. | **Transparent S3/R2 Auto-Offload**: SDK offloads trigger/batch payloads **>128 KB** before API ingress; payloads/outputs **>512 KB** persist in object storage instead of DB; `runs.retrieve()` returns `payloadPresignedUrl` / `outputPresignedUrl`. | **Lesson:** Dual-threshold auto-offload (small payloads inline, larger payloads offloaded at ingress) keeps DB rows lean, and presigned URLs avoid double-proxying reads through API servers.<br>**Trade-off:** Trigger.dev auto-hydrates payloads into Node worker memory on task start. Auto-hydrating 20–100 MB into Runtara's 256 MiB WASM guest would OOM; Runtara must keep `BlobRef` **lazy and opaque** inside WASM and stream only on the host. | [Trigger.dev Limits](https://trigger.dev/docs/limits) |
| **Inngest** | **256 KiB** event (Free) / **3 MiB** event (Pro/Business); **4 MiB** single `step.run` return; **32 MiB** total cumulative function run state (`output_too_large`). | **Explicit Reference Passing**: Prohibits large payloads in events/step outputs; users must upload to S3/object storage externally and pass `s3_uri` or IDs between steps. | **Lesson:** Cumulative run-state limits (32 MiB) parallel Runtara's checkpoint and `instance_events` growth across `Split`/`While` loops over documents.<br>**Trade-off:** Pure DIY S3 leaves TTL cleanup, retry idempotency, tenant isolation, and HITL preview UX to every workflow author. Runtara solves this natively via `run_blobs` + Tier 1 zero-config scratch storage. | [Inngest Usage Limits](https://www.inngest.com/docs/usage-limits) |
| **Windmill** | **10 GiB** workspace storage quota (Community; unlimited Enterprise); **no per-file S3 size cap**; **20 s** download timeout for `s3object` parameters. | **Workspace Object Storage + `S3Object` type**: `s3object` handles pass between steps and are hydrated by the worker into memory/disk before script execution. | **Lesson:** Typing file pointers as first-class workspace references decouples workflow graphs from storage configuration.<br>**Trade-off:** Worker-side hydration bounded by a 20 s download timeout breaks on large files or memory-constrained workers. Runtara's host-mediated streaming (extending `docs/sftp.md` Option B) handles multi-hundred-MB transfers with ~64 KiB buffers. | [Windmill Object Storage](https://www.windmill.dev/docs/core_concepts/object_storage_in_windmill) |
| **n8n** | Bounded by worker RAM in `default`/`database` mode; unbounded disk/bucket in `filesystem`/`s3` mode. | **`N8N_DEFAULT_BINARY_DATA_MODE`** (`filesystem`, `s3`, `database`, `azure`). Multi-worker queue mode requires shared NFS for `filesystem` or self-hosted **Business and Enterprise** plans for `s3`. Cleanup relies on bucket lifecycle rules. | **Lesson:** Local `filesystem` mode breaks horizontally scaled multi-worker/intake topologies without shared storage; object storage is mandatory for multi-node deployments.<br>**Trade-off:** Blind S3 bucket TTL rules risk deleting files still needed by multi-day HITL approvals or keeping stale PII too long. Runtara's `run_blobs` ledger pins blobs to live/parked run state. | [n8n Binary Data Mode](https://docs.n8n.io/hosting/scaling/binary-data/) |
| **AWS Step Functions** | **256 KiB** strict state input/output limit (`States.DataLimitExceeded`). | **Claim Check Pattern** (`{bucket, key}`) + **Distributed Map** (`ItemReader` reads S3 objects natively; `ResultWriter` writes child outputs to S3). | **Lesson:** Control-plane orchestration works best when the host plane ingests/streams bulk objects without materializing bytes in state history.<br>**Trade-off:** Raw `{bucket, key}` handles couple workflows to AWS topology and break multi-tenant portability. Runtara's opaque `{"$runtaraBlob": ...}` handle isolates tenants and stays portable across scratch and BYO backends. | [Step Functions Quotas](https://docs.aws.amazon.com/step-functions/latest/dg/limits-overview.html), [Distributed Map](https://docs.aws.amazon.com/step-functions/latest/dg/use-dist-map.html) |

### Key Synthesis for Runtara

1. **Lazy & opaque inside WASM, streaming on the host**: Unlike Trigger.dev or Windmill (which hydrate files into task memory), Runtara's WASM sandbox (`runtara-run`) has no filesystem, no sockets, and a 256 MiB default memory ceiling. `BlobRef` stays an ~200-byte JSON object inside WASM and only materializes on the `engine` host (or is passed to AI/storage providers host-side).
2. **Zero-config Tier 1 + Enterprise BYO Tier 2**: Combining Inngest/Temporal portability with Windmill's workspace storage model avoids forcing every user to provision S3 before running their first PDF workflow, while letting enterprises route all `BlobRef`s into their own sealed bucket with zero `.rt` changes.
3. **Run-lifecycle pinning over blind bucket TTLs**: Unlike n8n's bucket-only pruning, Runtara's runtime DB already tracks `pending`/`running`/`suspended` instances (`db_cleanup_worker.rs`), making run-aware blob pinning straightforward.

---

## 3. Hybrid Storage Model, `BlobRef` Handle & `run_blobs` Lifecycle (R3)

### 3.1 Canonical Opaque `BlobRef` Handle Shape

Every `BlobRef` carried in workflow inputs, step inputs/outputs, `trigger_event` payloads, `checkpoints`, `instance_state`, `DecisionDto`, or `dry_run` mocks uses the canonical sentinel shape:

```json
{
  "$runtaraBlob": "blob_019504a2-7c1e-7000-8000-abcdef123456",
  "filename": "invoice-2026-04.pdf",
  "contentType": "application/pdf",
  "sizeBytes": 14820411,
  "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
}
```

**Design invariants:**
- **Sentinel key `"$runtaraBlob"`** with value `blob_<uuidv7>` (validated via regex/parser in `runtara-dsl`) uniquely identifies a `BlobRef` object.
- **No storage topology in JSON**: Bucket names, object keys, connection IDs, storage endpoints, and presigned URLs **never** appear inside a `BlobRef`.
- **Why opaque handles instead of raw `s3://bucket/key` URIs?**
  1. **Tenant isolation**: A workflow or prompt-injected LLM tool output cannot forge a bucket/key belonging to another tenant. Every host resolution queries `run_blobs` inside `runtara_store_postgres::tenant_scope::scoped(tenant_id, ...)` under fail-closed RLS.
  2. **Zero-change portability**: Workflows run identically on local `file://` dev scratch, platform S3/GCS/Azure scratch, or a tenant's BYO bucket without editing `.rt` source or connection mappings.
  3. **Credential separation**: Neither WASM guests (`runtara-run`), `api`, `intake`, nor browser clients ever receive storage credentials or long-lived signed URLs.
  4. **Lifecycle & integrity tracking**: `run_blobs` provides atomic quota accounting, SHA-256 verification, retry idempotency, and HITL run pinning.

**Compatibility with `SchemaFieldType::File` (`crates/runtara-dsl/src/schema_types.rs`, `input_validation.rs`):**
- Existing `SchemaFieldType::File` and `ValueType::File` accept **either**:
  - Legacy inline `{ "content": "<base64>", "filename": "...", "mimeType": "..." }` (for backwards compatibility below the auto-offload threshold), **or**
  - Canonical `BlobRef` (`{ "$runtaraBlob": "blob_...", ... }`).
- **Auto-offload threshold**: At API/intake ingress (`256 KiB`, matching `Caps::receipt_body_bytes`), legacy inline `file` inputs ≥ 256 KiB are automatically offloaded to `BlobStore` on `engine` and replaced with a `BlobRef` before `TriggerEvent` / `ExecutionRequest` persistence. Inputs strictly below 256 KiB may remain inline or use `BlobRef` directly via the direct upload API.
- `validate_inputs` (`crates/runtara-dsl/src/input_validation.rs`) validates both the legacy `FileData` shape and the `BlobRef` shape (`$runtaraBlob` prefix, non-negative integer `sizeBytes`, 64-hex `sha256` when present).

### 3.2 Hybrid Storage Model

#### Tier 1 — Platform-Managed Ephemeral Scratch Store (Zero-Config Default)
- **Backend (`object_store = "0.14"`)**: Reuses the `object_store` driver stack already proven in `crates/runtara-artifact-store/Cargo.toml` (`s3://`, `gs://`, `az://`, `file:///`), configured via **`RUNTARA_BLOB_STORE_URL`** (falling back to `file://${DATA_DIR}/run-blobs` in single-node dev).
  - **Strict separation from `RUNTARA_ARTIFACT_STORE_URL`**: Workflow/agent artifacts are immutable, content-addressed, and platform-global; run blobs are tenant-isolated, mutable in lifecycle state, and ephemeral. Keeping `RUNTARA_BLOB_STORE_URL` separate allows independent buckets, IAM policies, KMS keys, and lifecycle rules.
  - **Role guard (`crates/runtara-server/src/roles.rs`)**: `RUNTARA_BLOB_STORE_URL` MUST be added to **both** `NOT_FOR_THE_API` and `NOT_FOR_INTAKE`. Only `Role::Engine` reads or writes the scratch store.
- **Strict key layout**:
  - Default unique-per-blob key: `<tenant_segment>/blobs/<blob_id>` (where `<tenant_segment>` is a sanitized/hashed tenant path segment with no `..` or cross-tenant collision). Unique keys prevent one blob's expiry or deletion from racing with another blob's creation.
  - Optional within-tenant content-addressed dedup: `<tenant_segment>/sha256/<sha256>` (only when explicitly enabled per deployment, and **never** deduplicated globally across tenants—preventing cross-tenant existence side-channels and ensuring clean tenant offboarding; governed by the shared-key GC invariant in §3.4).
- **Encryption at rest**:
  - **V1**: Bucket/store-managed **SSE-KMS** (`object_store` AWS/GCP/Azure KMS headers / bucket default encryption).
  - **Future `seal` DEK envelope extension (explicit trade-off)**: As verified in `crates/runtara-connections/Cargo.toml` (`seal` rev `1b2402b5`) and `crates/runtara-connections/src/sealed/mod.rs`, `SealClient` currently exposes `offer`/`admit`/`seal`/`send`/`connect_ssh`/`presign`/`verify`, and does **not** expose an arbitrary blob DEK `wrap_key`/`unwrap_key` RPC under `keyset_for_tenant(tenant_id)`. Adding per-tenant DEK wrapping in `seal` is a clean future cryptographic upgrade for customer-managed wrapping keys, **with an explicit architectural trade-off**: objects encrypted with a `seal`-wrapped DEK on the server **cannot** use direct client-to-bucket presigned PUT/GET URLs (clients would receive ciphertext) and **cannot** be passed via AWS Bedrock `source.s3Location` (Bedrock requires plain/SSE-KMS S3 objects). Therefore, Tier 1 V1 uses SSE-KMS + strict `<tenant_segment>/` isolation, and any future `seal` DEK envelope mode must route uploads/downloads/Bedrock through `engine` streaming rather than direct presigning.
- **Short TTL & strict caps**:
  - Default scratch retention: `72h` post-completion (`RUNTARA_BLOB_DEFAULT_TTL_HOURS=72`, aligned with `RUNTARA_DB_CLEANUP_MAX_AGE_DAYS=3`).
  - Default max single-file size: `256 MiB` (`RUNTARA_BLOB_MAX_FILE_BYTES=268435456`).
  - Default per-tenant active scratch quota: `10 GiB` (`RUNTARA_BLOB_TENANT_QUOTA_BYTES=10737418240`).

#### Tier 2 — Enterprise / BYO Workspace Storage Override
- **Workspace storage configuration (server DB, not `connection_defaults`)**:
  - Consistent with migration `20261214000000_drop_default_file_storage.sql`, do **not** revive `connection_defaults.is_default_file_storage`. Instead, add an explicit `tenant_blob_config` table (or columns on `tenants`) in the server database with fail-closed RLS and `scripts/roles/` grants if read by `api` (with mutations routed via `Engine` so `engine` validates connection existence, type, and permissions):
    - `tenant_id TEXT PRIMARY KEY`
    - `storage_mode TEXT NOT NULL CHECK (storage_mode IN ('platform_scratch', 'byo_connection'))`
    - `connection_id TEXT` (nullable; references tenant's sealed storage connection)
    - `bucket TEXT` (optional override/container name)
    - `prefix TEXT` (e.g., `runtara-blobs/{tenant_id}/`)
    - `ttl_policy TEXT NOT NULL DEFAULT 'retain' CHECK (ttl_policy IN ('ephemeral', 'retain'))`
- **Supported BYO connection types**:
  - **Available today in `crates/runtara-connections`**: `s3_compatible` and `aws_credentials` (`aws_service = "s3"`), both supporting `SealedCredentials::presign` (up to `MAX_PRESIGN_SECONDS`) and `seal` SigV4 streaming (`ServerStorageTransferBackend` in `sftp_host.rs`).
  - **Phase 4 expansion for parity**: Add `azure_blob_storage` (building on `azureSharedKey` / Azure SAS support already sketched in `crates/runtara-dsl/src/declared_connection.rs` and `crates/runtara-connections/src/sealed/mod.rs`) and `gcs` (OAuth2 service-account JSON + V4 signed URLs in `runtara-connections` + `seal`), and extend `ServerStorageTransferBackend` / `BlobStore` adapters beyond `"s3_compatible"` / `"aws_credentials"`.
- **Zero workflow code changes, `RunPermissions` separation & safe config switching**:
  - At blob creation, `engine` resolves the tenant's active `tenant_blob_config` and records `storage_kind`, `connection_id`, `bucket`, and `object_key` directly in `run_blobs`.
  - **Workspace-level `BlobStore` backing vs explicit workflow connections**: `tenant_blob_config.connection_id` is a workspace-level infrastructure binding resolved **host-side** by `BlobHost` under `tenant_id`; workflows do **not** declare `tenant_blob_config.connection_id` in `RunPermissions.connections` (`ConnectionsPermission::Declared`), preserving zero-code-change Tier 1 → Tier 2 portability. By contrast, explicit workflow-supplied connections (e.g., `http/download-to-blob`'s target HTTP connection, `sftp/transfer-to-blob`'s SFTP connection, `s3/put-blob`'s explicit S3 connection, or `docs/sftp.md` Option B's `sftp/transfer-to-storage` explicit `storage_connection_id`) **always** enforce `LaunchSlot` `check_connection_permission` in `RunPermissions.connections`.
  - When a tenant switches their workspace storage config from `platform_scratch` to `byo_connection` (or rotates to a new bucket), existing in-flight `BlobRef`s continue resolving via their recorded `run_blobs` binding, while newly created blobs land in the new backend—with zero `.rt` workflow edits.

### 3.3 PostgreSQL `run_blobs` & `tenant_blob_usage` RLS Schema

Place `run_blobs` and `tenant_blob_usage` in the **runtime database** (`crates/runtara-store-postgres/migrations/postgresql/064_run_blobs.sql`, forward migration after `063_instance_permissions.sql`), because blob lifetimes are coupled to `instances(instance_id)`, checkpoints, step retries, HITL waits, and `Engine::replay`.

```sql
-- 064_run_blobs.sql (runtime database)
CREATE TABLE run_blobs (
    blob_id          TEXT PRIMARY KEY,              -- "blob_<uuidv7>"
    tenant_id        TEXT NOT NULL,
    instance_id      TEXT REFERENCES instances(instance_id) ON DELETE SET NULL,
    storage_kind     TEXT NOT NULL CHECK (storage_kind IN ('platform_scratch', 'byo_connection')),
    connection_id    TEXT,                          -- NULL for platform_scratch; sealed conn ID for BYO
    bucket           TEXT,                          -- NULL when implied by store URL; bucket/container for BYO
    object_key       TEXT NOT NULL,
    filename         TEXT,
    content_type     TEXT NOT NULL,
    size_bytes       BIGINT NOT NULL CHECK (size_bytes >= 0),
    sha256           TEXT,                          -- 64 lowercase hex once committed
    state            TEXT NOT NULL CHECK (state IN ('uploading', 'ready', 'pinned', 'expired', 'deleted')),
    source_kind      TEXT NOT NULL CHECK (source_kind IN (
                         'direct_upload', 'webhook_intake', 'http_download',
                         'sftp', 's3', 'agent_output', 'dry_run_fixture'
                     )),
    idempotency_key  TEXT,                          -- deterministic durability/site key or Idempotency-Key
    pinned_until     TIMESTAMPTZ,
    expires_at       TIMESTAMPTZ NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_run_blobs_gc
    ON run_blobs (tenant_id, state, expires_at);

CREATE INDEX idx_run_blobs_instance
    ON run_blobs (tenant_id, instance_id)
    WHERE instance_id IS NOT NULL;

CREATE UNIQUE INDEX idx_run_blobs_idempotency
    ON run_blobs (tenant_id, instance_id, idempotency_key)
    WHERE instance_id IS NOT NULL AND idempotency_key IS NOT NULL;

CREATE INDEX idx_run_blobs_sha256
    ON run_blobs (tenant_id, sha256)
    WHERE sha256 IS NOT NULL;

CREATE INDEX idx_run_blobs_object_key
    ON run_blobs (tenant_id, storage_kind, COALESCE(connection_id, ''), COALESCE(bucket, ''), object_key);

ALTER TABLE run_blobs ENABLE ROW LEVEL SECURITY;
ALTER TABLE run_blobs FORCE ROW LEVEL SECURITY;
CREATE POLICY run_blobs_tenant_policy ON run_blobs
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));

-- Atomic runtime-DB quota ledger: prevents split-brain drift vs server DB
CREATE TABLE tenant_blob_usage (
    tenant_id     TEXT PRIMARY KEY,
    active_bytes  BIGINT NOT NULL DEFAULT 0 CHECK (active_bytes >= 0),
    active_count  BIGINT NOT NULL DEFAULT 0 CHECK (active_count >= 0),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE tenant_blob_usage ENABLE ROW LEVEL SECURITY;
ALTER TABLE tenant_blob_usage FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_blob_usage_tenant_policy ON tenant_blob_usage
    USING (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()))
    WITH CHECK (tenant_id = current_setting('runtara.tenant_id', true) OR (SELECT runtara_all_tenants()));
```

**SHA-256 Content Addressing & Retry Idempotency:**
- Streaming writes (`http/download-to-blob`, `sftp/transfer-to-blob`, `s3/get-blob`, chunked `engine` uploads) compute SHA-256 incrementally (`sha2::Sha256`) using fixed 64 KiB host buffers, matching `crates/runtara-sftp/src/transfer.rs`.
- Step retries and durable replays supply a deterministic `idempotency_key` derived from the step's durability key / launch site (or HTTP `Idempotency-Key` header for direct upload init):
  - If a row in `ready` or `pinned` state already exists for `(tenant_id, instance_id, idempotency_key)`, the host returns the existing `BlobRef` immediately without re-downloading or double-counting quota.
  - If an earlier attempt crashed in `uploading`, the retry cleans up/overwrites the uncommitted staging object and transitions atomically to `ready` once `size_bytes` and `sha256` match.
- Platform scratch reads verify streaming SHA-256 against `run_blobs.sha256` (mirroring `ObjectArtifactStore::get` integrity checks in `crates/runtara-artifact-store/src/object.rs`) and fail with `BLOB_CORRUPT` on mismatch.

### 3.4 Operational Guardrails

#### 1. Active / Parked HITL Run Pinning & Cleanup Safety
- Workflows parked on `wf/wait-for-signal`, `wf/wait-for-instances`, `wf/delay`, or `pause` sit in `suspended` status indefinitely (`crates/runtara-environment/src/execution_timeout.rs`).
- **Pinning invariant**: `BlobGcWorker` **MUST NOT** expire or delete any `run_blobs` row where:
  - Its owning `instance_id` is in a non-terminal status (`pending`, `running`, `suspended`), OR
  - Another non-terminal run holds a pin/reference to it (e.g., child run started via `control/start` passing a parent `BlobRef`, or `Engine::replay`), OR
  - `state = 'pinned'` or `expires_at > NOW()`.
- **Transition on completion**: When an instance enters a terminal state (`completed`, `failed`, `cancelled`), any blobs pinned solely by that instance revert to standard post-completion retention (`expires_at = GREATEST(expires_at, finished_at + retention_window)`).
- **Orphaned `uploading` and pre-launch staging rows (`instance_id` FK timing)**:
  - Uncommitted `uploading` rows carry a short staging expiry (e.g., `30 min`). On expiry, `BlobGcWorker` aborts any S3 multipart upload, deletes any partial staging object, releases reserved `tenant_blob_usage` bytes, and marks the row `deleted`.
  - `execution_engine::queue` and `enqueue_trigger_event` write only `execution_requests` in the **server DB**; the `instances` row in the **runtime DB** does not exist until `trigger_worker` launches the run. Therefore, `run_blobs.instance_id` MUST remain `NULL` at queue admission (extending pre-launch `expires_at` if queue wait requires) and is bound atomically only when `instances` is inserted at **launch**.
  - Committed `ready` blobs with `instance_id IS NULL` (from `direct_upload` never submitted to a workflow start, or `webhook_intake` rejected/deduplicated before launch) carry a short pre-launch TTL (e.g., `2 hours`), promoted to full run-pinned lifecycle once `instances` is created at launch.
- **Interaction with `db_cleanup_worker.rs` (`cleanup_old_instances` / `cleanup_removed_records`)**: Because `run_blobs.instance_id` uses `ON DELETE SET NULL`, whenever `db_cleanup_worker` deletes terminal instances past `RUNTARA_DB_CLEANUP_MAX_AGE_DAYS` (`cleanup_old_instances` at `crates/runtara-environment/src/db_cleanup_worker.rs:373`) or purges removed generations (`cleanup_removed_records` at `line 466`), it MUST unpin and mark associated `run_blobs` rows `expired` (with `expires_at = NOW()` when purged) in the same cleanup batch so blobs are never left orphaned indefinitely with `instance_id = NULL`.

#### 2. Per-File, Per-Run, and Per-Tenant Quotas (Anti-Under-Declaration)
- **Three-tier bounds**:
  1. **Per-file cap**: `256 MiB` default for Tier 1 scratch (configurable up to `5 GiB` for Tier 2 BYO streaming, matching `DEFAULT_MAX_TRANSFER_BYTES`).
  2. **Per-run aggregate cap**: Maximum total bytes (e.g., `1 GiB` default) and maximum blob count (e.g., `500` default) per `instance_id`, preventing `Split`/`While` loops from exhausting storage.
  3. **Per-tenant active quota**: Enforced atomically in the runtime DB via `SELECT ... FROM tenant_blob_usage WHERE tenant_id = $1 FOR UPDATE` before reserving `uploading` space (serialized per tenant, never trusting client-declared sizes alone), comparing against the tenant's configured limit (`10 GiB` default). Overflows return HTTP 413 / `BLOB_QUOTA_EXCEEDED`.
- **Defenses against client/upstream size under-declaration**:
  - **Presigned PUT URLs**: Note that `crates/runtara-environment/src/outbound_http/presign.rs:19, 115-122` currently rejects `?` in paths and only appends `rsct` for `Presigning::AzureSharedKey`, and `object_store::signer::Signer::signed_url` does not natively emit S3 `content-length-range` POST/PUT conditions. Therefore, direct presigned PUTs require the client to declare an exact `sizeBytes` in `upload-init`, bind exact `Content-Length` as a signed header on the presigned PUT (falling back to `PUT /api/runtime/blobs/{blobId}/content` streaming via `api` → `engine` when exact `Content-Length` cannot be signed or `Signer` is unavailable), and at `POST /api/runtime/blobs/{blobId}/commit`, `engine` issues a `HEAD` / `object_store::head` check verifying `actual_size == declared_size` and `actual_size <= per_file_cap`, reconciling `tenant_blob_usage.active_bytes` and deleting the object + failing `commit` on mismatch.
  - **Host-side streaming (`http/download-to-blob`, `sftp/transfer-to-blob`, chunked `engine` upload)**: Enforce `effective_max = min(requested_max_bytes, per_file_cap, remaining_run_quota, remaining_tenant_quota)` byte-by-byte mid-stream; abort transfer, delete partial object/multipart upload, and release quota reservation immediately on overflow.

#### 3. `BlobGcWorker` Sweeping & Shared `object_key` Race Safety
- New periodic loop on `Role::Engine` (`Workers::detached` / `BlobGcWorker` in `crates/runtara-environment`, wrapped in `tenant_scope::system` to list tenants and `tenant_scope::scoped(tenant_id, ...)` per tenant).
- **BYO `ttl_policy` handling**: For `storage_kind = 'byo_connection'`, `BlobGcWorker` deletes underlying objects **only** when `ttl_policy = 'ephemeral'`; when `ttl_policy = 'retain'`, GC transitions `run_blobs.state` to `expired`/`deleted` and decrements `tenant_blob_usage` metadata while leaving the customer's bucket object intact.
- **Shared `object_key` GC invariant**:
  - **Recommended default (no shared `object_key`s)**: Every `run_blobs` row owns a unique `<tenant_segment>/blobs/<blob_id>` key, and `Engine::replay` / child-run references pin via a `run_blob_pins(blob_id, tenant_id, instance_id)` join table rather than aliasing mutable rows onto one `object_key`.
  - **If shared keys are ever enabled** (e.g., optional within-tenant `<tenant_segment>/sha256/<sha256>` dedup): `BlobGcWorker` **MUST** acquire a per-`(tenant_id, sha256)` (or per-`(tenant_id, object_key)`) PostgreSQL advisory lock (`pg_advisory_xact_lock` / key lock) held **across both** the DB zero-reference check (`state IN ('uploading', 'ready', 'pinned')`) and the `object_store::delete` call itself—preventing a concurrent dedup insert from reusing the object key between the DB check and the object-store delete.

#### 4. `Engine::replay`, Step Retry (`retry_instance`), and `DryRunSetup` / `DryRunHost`
- **`Engine::replay`**: Before cloning `inputs` into a new `instance_id`, `engine` walks input JSON for `"$runtaraBlob"` handles, verifies every referenced blob belongs to `tenant_id` and is in `ready`/`pinned` state (failing fast with `BLOB_EXPIRED` if already GC'd), and pins the referenced blob to the new `instance_id` (via `run_blob_pins` + extending `expires_at`, or via refcounted alias rows under the §3.4(3) advisory-lock invariant).
- **Step retry (`retry_instance` / `prepare_retry_from_step`)**: Blobs produced by steps *before* `from_step` remain pinned to the run; blobs produced *at or after* `from_step` are unpinned / eligible for normal expiry while the re-executed steps run idempotently under their deterministic `idempotency_key`.
- **`DryRunSetup` & `DryRunHost` (`crates/runtara-component-host/src/dry_run/mod.rs`, `crates/runtara-dsl/src/lisp_steps/dry_run.rs`)**:
  - `DryRunSetup` adds optional `blob_fixtures: BTreeMap<String, DryRunBlobFixture>` (small inline base64/UTF-8 test fixtures scoped strictly in memory or ephemeral dry-run prefix for the duration of the dry run, or read-only validation of an existing tenant-owned `BlobRef`).
  - `dry_run_prepare` (`scalar_example("file")` in `crates/runtara-dsl/src/lisp_steps/dry_run.rs`) emits a valid mock `BlobRef` skeleton (`{"$runtaraBlob": "blob_mock_...", "filename": "example.pdf", ...}`) instead of `""`.
  - `DryRunHost` **never** mutates or deletes real `run_blobs` rows or BYO buckets. Under `UnmockedMode::Real`, read-only blob capabilities may read tenant-owned fixtures/blobs, while write/delete/transfer capabilities fail closed or write only to ephemeral dry-run fixtures.

---

## 4. Zero-Copy Host-Mediated Streaming & Cross-Component Design (R4)

### 4.1 Architecture & Trust Boundaries

Extending `docs/sftp.md` Option B, `BlobHost` (`crates/runtara-component-host`) and `NativeBlobHost` (`crates/runtara-server`, engine role only) mediate all blob I/O on the host behind `/v1/blobs/*`:

```text
WASM Guest (runtara-run: Landlock ABI::V6 + seccomp, no FS, no sockets)
   │  POST /v1/blobs/{from-http | to-http | info}
   │  POST /v1/connections/{connection_id}/sftp (transfer_to_blob / transfer_from_blob)
   │  POST /v1/http (or /v1/ai/document with BlobRef hydration)
   ▼  (FD 4 Unix socketpair → HTTP/2 → mTLS run channel)
ApiLaunches (crates/runtara-component-host/src/api_launches.rs)
   │  1. Enforce LaunchSlot RunPermissions (connections, public_http)
   │  2. Enforce Caps + per-run / per-tenant quota & idempotency_key
   ▼
BlobHost / SftpHost / OutboundHttpHost (Role::Engine ONLY)
   │  3. Resolve tenant_id from LaunchSlot Binding (never guest JSON)
   │  4. Query/lock run_blobs & tenant_blob_usage under tenant_scope::scoped
   │  5. Stream chunks (64 KiB) between seal (HTTP/S3/SFTP) & BlobStore (object_store / BYO)
   ▼
Tier 1 (RUNTARA_BLOB_STORE_URL via object_store)  OR  Tier 2 (seal → BYO S3 / Azure / GCS)
```

### 4.2 Generalizing `docs/sftp.md` Option B Across Bridges

#### 1. HTTP ↔ Blob Streaming via `seal`
- **Workflow API endpoints (`crates/runtara-workflow-api`)**:
  - `POST /v1/blobs/from-http`: Accepts `{ destination: OutboundDestination, method, headers, timeoutMs, maxBytes, filename, contentType, idempotencyKey }`.
  - `POST /v1/blobs/{blobId}/to-http`: Accepts `{ destination: OutboundDestination, method, headers, bodyTemplate (raw / multipart form field wrapping blob), timeoutMs }`.
  - `GET /v1/blobs/{blobId}/meta`: Returns validated `BlobRef` metadata without bytes.
- **Host execution**:
  - `ApiLaunches` checks `LaunchSlot` (`RunPermissions.connections` for `OutboundDestination::Connection`, or `RunPermissions.public_http` + SSRF private-IP block for `OutboundDestination::Public`).
  - For downloads: host calls `OutboundHttpHost::request_streamed` (bypassing the 8 MiB `send_bounded` buffer ceiling while keeping `StreamLimits` stall/first-byte timeouts), streams frames directly into `BlobStorageSink` (64 KiB chunks, running SHA-256, `max_bytes` abort), commits `run_blobs`, and returns the `BlobRef`.
  - For uploads: today `SealedCredentials::send` (`crates/runtara-connections/src/sealed/mod.rs:926-986`) takes `http::Request<Option<Vec<u8>>>`, hashes the body in memory with `Sha256::digest` for SigV4, and wraps it in `Full::new`, while `OutboundHttpHost::request_streamed` (`crates/runtara-component-host/src/outbound_http.rs:88-98`) only streams *responses* (`RequestOptions.body` is `Option<Vec<u8>>`, `REQUEST_DEADLINE = 120 s` at `sealed/mod.rs:162`). Phase 3 extends `SealedCredentials` / `seal-client` (`SendRequest`) and `OutboundHttpHost` with a streaming request-body path (`send_request_streamed` using the precomputed `run_blobs.sha256` or `UNSIGNED-PAYLOAD` for SigV4 and aligning upload deadlines) so host `BlobStorageStream` pipes directly through `seal` without buffering whole files in host RAM; for S3/multi-part targets, bounded chunked/multipart adapters (e.g., 5 MiB S3 parts as in `S3UploadSink` at `sftp_host.rs:45`) also remain usable where single-shot buffered `send` applies.
- **Guest exposure**: Exposed in `crates/agents/runtara-agent-http` (e.g., `download-to-blob`, `upload-from-blob` capabilities) with zero raw bytes entering WASM.

#### 2. S3 & SFTP Blob Bridges
- **SFTP (`crates/runtara-sftp-contract`, `crates/runtara-sftp`, `crates/runtara-server/src/api/services/sftp_host.rs`, `crates/agents/runtara-agent-sftp`)**:
  - Generalize `StorageTransferBackend` in `crates/runtara-sftp/src/transfer.rs` so `SftpRequest` (`POST /v1/connections/{connection_id}/sftp`) adds `TransferToBlob` and `TransferFromBlob` (returning/accepting `BlobRef`, bypassing the 16 MiB Option A cap up to `DEFAULT_MAX_TRANSFER_BYTES = 5 GiB` or tenant quota).
  - **`LaunchSlot` permission check**: `ApiLaunches` enforces `check_connection_permission(slot, &connection_id)` on the explicit SFTP `connection_id` (while `BlobStore` resolution under `tenant_blob_config` remains an implicit host-side workspace backing; by contrast, `docs/sftp.md` Option B's `sftp/transfer-to-storage` continues enforcing `RunPermissions.connections` on both the SFTP connection and its explicit `secondary_connection_id()`).
- **S3 (`crates/agents/runtara-agent-s3-storage`)**:
  - Add `get-blob` (streams S3 object via `seal` directly into `BlobStore`, returning `BlobRef`) and `put-blob` (streams `BlobRef` via `seal` S3 single PUT or 5 MiB `S3UploadSink` multipart upload, returning `{ bucket, key, sha256, etag }`).
  - Enforces `check_connection_permission(slot, &connection_id)` on the explicit S3 connection, lifting the effective 8 MiB download / 16 MiB upload bottleneck of `runtara-agent-s3-storage` while preserving zero-code-change Tier 1 / Tier 2 `BlobStore` portability.

#### 3. Intake / Webhook Attachment Offload & Direct Upload API
- **Strict Role Isolation (`crates/runtara-server/src/roles.rs`, `engine/wire.rs`)**:
  - `intake` (`RUNTARA_ROLE=intake`) holds NO runtime DB, NO `RUNTARA_BLOB_STORE_URL`, NO `RUNTARA_SEAL_WRAPPING_KEY`, and NO `connection_data_entity` access (`NOT_FOR_INTAKE`).
  - `api` (`RUNTARA_ROLE=api`) holds NO runtime DB, NO `RUNTARA_BLOB_STORE_URL`, NO `RUNTARA_SEAL_WRAPPING_KEY`, and NO `SealedCredentials` (`NOT_FOR_THE_API`).
- **Overcoming `RemoteEngine` & `listener.rs` 96 MiB Buffering Limits & Axum `DefaultBodyLimit`**:
  - Verified constraints: `RemoteEngine::serve` (`crates/runtara-server/src/engine/remote.rs:41, 50, 646`) currently buffers request bodies via `handed_over` up to `HANDED_OVER_LIMIT = 96 MiB` (`webhook_max_body_bytes()` for `Served::Events`), `Transport::send` takes `http::Request<Bytes>` (`Full::new(body)`), `wire::OPERATIONS` buffers up to `OPERATION_LIMIT = 96 MiB` (`crates/runtara-server/src/engine/listener.rs:58`), and Axum layers apply `DefaultBodyLimit::max(TENANT_REQUEST_BODY_LIMIT_BYTES)` (96 MiB at `server.rs:4159`) and `DefaultBodyLimit::max(webhook_max_body_bytes())` (10 MiB default at `server.rs:4223`).
  - Therefore, streaming blob upload routes (`PUT /api/runtime/blobs/{blobId}/content`) and streaming multipart webhook offload routes MUST explicitly disable/override `DefaultBodyLimit` (`DefaultBodyLimit::disable()` with explicit streaming byte caps) and bypass `handed_over` / `to_bytes(..., 96 MiB)` by implementing:
    - A **streaming mTLS `Transport::send_streamed`** method taking `http::Request<axum::body::Body>` on `/engine/v1/blobs/stream/{blob_id}` (for `api` with `presented` verification, and for `intake` on an intake-only streaming offload path matching `ASKED_BY_INTAKE`), **or**
    - **Bounded chunked `wire::OPERATIONS`** (`InitBlobUpload` → `UploadBlobChunk` at 4–8 MiB per frame → `CommitBlobUpload`), which keeps every `wire` RPC safely under `OPERATION_LIMIT` and `HANDED_OVER_LIMIT`.
- **Fixing `capture_http_event` Verification Ordering (`crates/runtara-server/src/api/handlers/events.rs`)**:
  - *Current repo bug*: `capture_http_event` parses/buffers the entire multipart request (`parse_multipart`) **before** `TriggerRepository::get_by_id` and `webhook_verification::ByTrigger` (`check.check`).
  - *Required ordering*:
    1. Reject `metadata.run_label.is_some()` (existing check).
    2. Look up `trigger` via `TriggerRepository::get_by_id` (scoped via `finding_the_tenant`) and verify `trigger.active` and `is_served_tenant` **before** reading the request body.
    3. **Non-multipart webhooks**: Buffer raw bytes up to `webhook_max_body_bytes()` (required because HMAC signature checks hash raw body bytes via `seal.verify`). After `check.check` succeeds, if `bytes.len() >= 256 KiB` (or binary non-JSON), offload to `engine` via `wire::ASKED_BY_INTAKE` (`OffloadIntakeBlob`) and replace inline base64 with `BlobRef`.
    4. **Multipart webhooks**: `intake` may stream multipart file parts to `engine` (over streaming mTLS or bounded `UploadIntakeBlobChunk` RPCs into `object_store` multipart / `file://` streaming—never directly to S3 presigned PUT URLs, because S3 SigV4 presigned PUT requires a fixed `Content-Length`) **only** after header-based verification passes or when the trigger has no `WebhookCheck`. Triggers whose `WebhookCheck` uses `fields`-based verification (e.g., `"mailgun"` in `crates/runtara-connections/src/webhooks.rs:140-144`) MUST buffer and verify text fields within `webhook_max_body_bytes()` before offloading to `engine`, rejecting oversized unverified multipart forms so unauthenticated callers cannot stream arbitrary bytes into `engine` or object storage. Accepted attachments become pre-launch `BlobRef`s (`instance_id = NULL`, short 2 h staging TTL) under `body.files.<field>` instead of base64 `"data"`.
- **Authenticated Direct Upload API (`api` → `engine`)**:
  - `POST /api/runtime/blobs/upload-init` (`Permission::WorkflowExecute` or dedicated `BlobWrite`): `api` forwards via `Engine::init_blob_upload` (`wire::InitBlobUpload`, carrying `presented`). `engine` reserves quota in `tenant_blob_usage`, inserts `run_blobs` (`state = 'uploading'`), and returns `{ blobId, uploadMode: "presigned_put" | "engine_proxy", uploadUrl, maxBytes, expiresAt }`.
    - When `object_store` signer or BYO S3/Azure/GCS supports presigning **and** the caller declares exact `sizeBytes`, `uploadUrl` is a presigned PUT URL bound to exact `Content-Length` directly to object storage (zero bytes through `api` or `engine`).
    - When using `file:///` local scratch (where `ObjectArtifactStore::signer` is `None`), unknown streaming length, or `seal`-enveloped mode, `uploadUrl` points to `PUT /api/runtime/blobs/{blobId}/content` on `api` (with `DefaultBodyLimit::disable()` + streaming byte cap), which streams `axum::body::Body` over mTLS `Transport::send_streamed` to `engine` without full-body buffering.
  - `POST /api/runtime/blobs/{blobId}/commit`: `engine` verifies the object via `HEAD` (verifying `actual_size == declared_size` and `<= per_file_cap`, plus streaming SHA-256 on scratch), reconciles `tenant_blob_usage`, transitions `uploading` → `ready`, and returns the canonical `BlobRef`.

#### 4. Native Document / PDF Support in `runtara-ai` & `runtara-agent-ai-tools` + Bounded PDF Tooling
- **Current verified baseline**: `crates/runtara-ai/src/features.rs` only defines `Chat`, `VisionToText`, `Embeddings`, `ImageGeneration`, `ImageEditing`; `crates/runtara-ai/src/message.rs` `UserContent` only has `Text` and `ToolResult`; and `vision_to_text` in `crates/agents/runtara-agent-ai-tools/src/lib.rs` only handles base64/URL images.
- **Verified primary provider document/PDF limits**:

| Provider | Native Document Wire Shape | Verified Size & Page Limits | Host Hydration Strategy (using Phase 3 streaming `seal` / chunked adapters) |
|---|---|---|---|
| **Anthropic** (`/v1/messages`) | `{"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": ...}}` or `source.type = "file"` (`file_id` via Files API) | **128 MB** max request (1P) / **20–32 MB** (partner clouds); **100 pages** (<1M context) or **600 pages** (1M context); Files API up to **500 MB** | ≤ 16 MiB raw: host splices base64 JSON block into `seal` outbound body. > 16 MiB or multi-turn: host streams blob via Phase 3 streaming `seal` `SendRequest` / multipart to Anthropic Files API and injects `file_id`. |
| **Google Gemini** (`generateContent`) | `inline_data` (`mime_type: "application/pdf"`, base64) or `file_data` (`file_uri` via Gemini Files API) | **50 MB** per PDF, up to **1,000 pages**; inline recommended **< 20 MB**; Files API stages up to **2 GB** for **48 hours** | ≤ 15 MiB raw: host splices `inline_data`. > 15 MiB or multi-turn: host uploads via Gemini Files API resumable/chunked upload through `seal` and references `file_uri`. |
| **OpenAI** (`chat/completions` / `responses`) | `{"type": "file", "file": {"filename": ..., "file_data": "data:application/pdf;base64,..."}}` or `file_id` via `/v1/files` | **100 pages** max; **~32–50 MB** total request size (PDF-only in Chat Completions; +33% base64 overhead) | ≤ 16 MiB raw: host splices `file_data`. > 16 MiB or multi-turn: host uploads via `/v1/files` through streaming `seal` `SendRequest` and passes `file_id`. |
| **AWS Bedrock** (`Converse` / `ConverseStream`) | `document` block with `source.bytes` or `source.s3Location` (`s3://bucket/key`) | **`source.bytes` capped at 4.5 MB** per document (max **5 documents** per request); `s3Location` works for larger S3 docs (incompatible with Bedrock citations) | ≤ 4.5 MB: host splices `bytes` (raw in AWS JSON/SDK shape). > 4.5 MB: use `s3Location` only if BYO/same-account SSE-KMS S3 is configured; otherwise split via bounded PDF tool (`pdf/split-pages`). |

- **Host-side AI hydration (zero WASM buffering)**:
  - Extend `runtara-ai` with `Feature::Document` and `UserContent::Document(DocumentRef)` (carrying `BlobRef`, optional page range, and extraction/citation options).
  - Add a host-side AI blob hydration path (either `POST /v1/http` blob-template splicing or a dedicated `/v1/ai/document` host endpoint on `BlobHost` / `OutboundHttpHost`) so `runtara-agent-ai-tools` passes `{ connection_id, model, prompt, documents: [BlobRef] }` to the host, and `engine` streams/base64-encodes or uploads to the provider's Files API directly through `seal` without buffering 20–50 MB inside WASM.
- **Optional bounded host-side PDF utility (`pdf/inspect`, `pdf/split-pages`, `pdf/extract-text`, `pdf/render-pages`)**:
  - Runs on the **host** (or a dedicated sandboxed PDF worker binary under Landlock/seccomp with memory/CPU `rlimit`s, **never** inside `runtara-run` guest linear memory), reading input `BlobRef`s and writing output page-chunk/PNG `BlobRef`s directly to `BlobStore`.
  - Bounded by strict ceilings: max input size (`256 MiB`), max pages (`1,000`), max output blobs per call (`100`), worker timeout (`60 s`), and per-tenant concurrency semaphore—allowing workflows to chunk 100+ page scans into ≤ 4.5 MB / ≤ 10-page batches for Bedrock, OpenAI, or Anthropic.

#### 5. HITL Console Previews on a Safe / Separate Origin (`RUNTARA_BLOB_PREVIEW_ORIGIN`)
- `DecisionDto`, `step_events`, and `GetOutput` surface `BlobRef` objects; raw base64 is never embedded in decision payloads.
- **Role-isolated preview delivery**:
  - Console requests `GET /api/runtime/blobs/{blobId}/preview-url` (authenticated via JWT/API key + `Permission::WorkflowRead` + `presented`).
  - `api` asks `Engine::create_blob_preview_token` (`wire::CreateBlobPreviewToken`, verified via `presented` and `Permission::WorkflowRead`). `engine` verifies `tenant_id` ownership in `run_blobs` and selects one of two safe paths:
    1. **Safe non-active MIME on a signer-capable store**: When `content_type` is a safe inline type (e.g., `application/pdf`, `image/png`, `image/jpeg`) and **not** an active/executable MIME type (`text/html`, `image/svg+xml`, `application/xhtml+xml`, `application/javascript`), `engine` may mint a short-lived presigned GET URL (e.g., 60 s TTL). Note that `crates/runtara-environment/src/outbound_http/presign.rs:19, 115-122` only appends `rsct` for `AzureSharedKey` and `object_store::signer::Signer::signed_url` does not natively emit S3 `response-content-disposition`; therefore, active MIME types **MUST NOT** redirect to raw presigned GET URLs unless `response-content-disposition=attachment` is explicitly guaranteed on the signed URL.
    2. **Safe separate-origin proxy (`file://`, or any active/executable MIME)**: `engine` mints a short-lived HMAC-signed preview capability token (`tenant_id`, `blob_id`, `exp`, `nonce`) targeting **`RUNTARA_BLOB_PREVIEW_ORIGIN`** (e.g., `https://blobs.runtara.example`—a distinct origin from the console app so browser cookies/localStorage/session tokens are isolated). Because browsers never reach `engine`'s internal mTLS listener in split-role mode, the **`api` process** serves `RUNTARA_BLOB_PREVIEW_ORIGIN` (`GET /blobs/preview/{token}`) and forwards the preview capability token to a dedicated **`Peer::Api`-only streaming mTLS preview endpoint** on `engine` (`/engine/v1/blobs/preview/{token}`, outside `Served` and outside `wire::OPERATIONS`, preserving `Served::has_a_caller()` at `listener.rs:263` without buffering `Bytes` or requiring browser cookies on `wire::PRESENTED`). `engine` validates the HMAC token and streams `axum::body::Body` back through `api`.
  - **Mandatory response hardening on `RUNTARA_BLOB_PREVIEW_ORIGIN`**:
    - `X-Content-Type-Options: nosniff`
    - `Content-Security-Policy: sandbox; default-src 'none'; img-src 'self'; style-src 'none'; script-src 'none'` (disables active HTML/SVG/PDF JavaScript execution)
    - `Referrer-Policy: no-referrer`
    - `Cache-Control: private, no-store`
    - `Content-Disposition: attachment` for active/executable MIME types (`text/html`, `image/svg+xml`, `application/xhtml+xml`, `application/javascript`).

---

## 5. Sibling-Repository Boundary Contracts (R4)

`runtara` owns the runtime, `BlobRef` lifecycle, host streaming, and platform agents. Sibling repositories interact strictly across the following interface contracts:

1. **`runtarahq/runtara-compiler`**:
   - **`BlobRef` pass-through**: Treat `{"$runtaraBlob": ...}` as an ordinary JSON/map value in Runtara Lisp (`runtara-lisp-rt`); no compiler-side blob resolution or special AST node is needed.
   - **Static connection extraction for `RunPermissions`**: When a workflow invokes a capability that accepts both a primary connection and a secondary `storage_connection_id` (such as `docs/sftp.md` Option B's `sftp/transfer-to-storage`), static analysis via `runtara_dsl::lisp_steps::summary::collect_static_connections` (used by `extract_lisp_connection_ids` in `crates/runtara-server/src/api/utils/connection_validation.rs:23`) MUST surface all literal connection IDs so `ConnectionsPermission::Declared` admits both connections cleanly (whereas workspace `tenant_blob_config.connection_id` backing for `BlobRef` does not require declaration in `.rt`).
   - **ABI & debug telemetry**: No change to `runtara-lisp-component` ABI. `runtara-lisp-component` (`step_debug_start` and `step_debug_end`) preserves compact `BlobRef` objects (~200 bytes, well under `MAX_STEP_INPUT_STRING_BYTES = 4 KiB`) while substituting/truncating oversized non-`BlobRef` step outputs.

2. **`runtarahq/runtara-integrations`**:
   - **Canonical schema adoption**: Connector capabilities that accept or emit documents/attachments (`email`, `slack`, `google_drive`, `hubspot`, `ocr`, etc.) adopt the canonical `BlobRef` JSON shape (`{"$runtaraBlob": "blob_...", "filename", "contentType", "sizeBytes", "sha256"}`) in `CapabilityInput`/`CapabilityOutput` metadata.
   - **Host-mediated HTTP blob transport only**: Integration WASM components interact with `BlobRef` exclusively via `runtara-http` / `runtara-agent-kit` helpers calling `/v1/blobs/*` (`from-http`, `to-http`, `meta`). No integration component ever receives storage credentials, bucket URLs, or OS filesystem paths.
   - **Declared storage connections**: Any vendor object storage connection declared in `runtara-integrations` (`connections/<id>/connection.json`) MUST pass `cargo run -p runtara-connections --features test-util --example connection_conformance -- check <dir>` and declare `seal`-compatible injection/presign policies (e.g., `azureSharedKey` or OAuth2/SigV4).

3. **`runtarahq/runtara-frontend`**:
   - **File upload UX**: For `SchemaFieldType::File` workflow start forms and HITL decision attachments, replace base64 JSON encoding with `POST /api/runtime/blobs/upload-init` → direct upload (`PUT` to presigned URL or `PUT /api/runtime/blobs/{blobId}/content`) → `POST /api/runtime/blobs/{blobId}/commit`, submitting the returned `BlobRef` JSON.
   - **Timeline & HITL preview UX**: Detect `{"$runtaraBlob": ...}` in run inputs, step debug events, run outputs, and `DecisionDto` facts; call `GET /api/runtime/blobs/{blobId}/preview-url` and render PDFs/images inside an `<iframe sandbox>` or external tab pointing at `RUNTARA_BLOB_PREVIEW_ORIGIN`, never via `data:` URIs or inline HTML on the console origin.
   - **Workspace BYO storage & dry-run fixtures**: Provide workspace settings UI to bind/unbind a sealed storage connection (`s3_compatible`, `aws_credentials`, later `azure_blob_storage`/`gcs`) as the tenant's `BlobRef` store, and dry-run UI to upload/attach `blob_fixtures` or mock `BlobRef` values in `DryRunSetup`.

---

## 6. Phased Implementation Plan

### Phase 1 — Core `BlobRef` Contract, `run_blobs` RLS Ledger & Hybrid `BlobStore` Foundation
- **Touchpoints (`runtara`)**:
  - `crates/runtara-dsl/src/blob_ref.rs` (new), `schema_types.rs`, `input_validation.rs`: Canonical `BlobRef` struct (`$runtaraBlob`, `filename`, `contentType`, `sizeBytes`, `sha256`), serde validation, coexistence with `SchemaFieldType::File`.
  - `crates/runtara-core/src/persistence/blobs.rs` (new): `BlobRecord`, `BlobState`, `BlobLedger` trait, `BlobQuotaConfig`.
  - `crates/runtara-store-postgres/migrations/postgresql/064_run_blobs.sql` (new) + `crates/runtara-store-postgres/src/blobs.rs` (new): `run_blobs` and `tenant_blob_usage` tables with fail-closed RLS (`runtara-tenant-scope`), atomic quota reservation/reconciliation, SHA-256 lookup, and idempotency key constraint.
  - `crates/runtara-blobs` (new crate, or `blob` module in `crates/runtara-artifact-store` sharing `object_store = "0.14"` + `rustls` `ring`): `BlobStore` abstraction over `RUNTARA_BLOB_STORE_URL` (`file:///`, `s3://`, `gs://`, `az://`) with `<tenant_segment>/blobs/<blob_id>` key layout, SSE-KMS headers, streaming SHA-256 sink/reader, and `Signer` presign support.
  - `crates/runtara-server/src/roles.rs`: Add `RUNTARA_BLOB_STORE_URL` to both `NOT_FOR_THE_API` and `NOT_FOR_INTAKE`.
- **Failure & Edge-Case Handling**:
  - Unscoped DB access fails closed at PostgreSQL RLS (`runtara_all_tenants()`).
  - Read SHA-256 mismatch fails with `BLOB_CORRUPT`; reservation exceeding tenant quota rolls back cleanly without leaking `active_bytes`.
- **Verification / Acceptance Tests**:
  - `runtara-store-postgres` integration tests: RLS isolation (`scoped(t1)` cannot see `t2`; unscoped fails), atomic `tenant_blob_usage` `FOR UPDATE` concurrency test, `(tenant_id, instance_id, idempotency_key)` retry deduplication test.
  - `runtara-blobs` unit/integration tests: streaming SHA-256 verification on write and read, `file:///` fallback, S3-compatible test (`RustFS`) with presigned PUT/GET.
  - `roles::tests` verifying `RUNTARA_BLOB_STORE_URL` is rejected on `Role::Api` and `Role::Intake`.

### Phase 2 — Workflow API `/v1/blobs/*`, `BlobHost`, `Engine` Wire & Direct Upload / Safe Preview Endpoints
- **Touchpoints (`runtara`)**:
  - `crates/runtara-workflow-api/src/blobs.rs` (new) & `lib.rs` / `server.rs`: `/v1/blobs/meta`, `/v1/blobs/from-http`, `/v1/blobs/{id}/to-http` contracts and route wiring.
  - `crates/runtara-component-host/src/blob_host.rs` (new), `api_launches.rs`, `lib.rs`: `BlobHost` trait + `ApiLaunches` routing enforcing `LaunchSlot` `RunPermissions` and `instance_id`/`tenant_id` binding.
  - `crates/runtara-server/src/engine.rs`, `engine/wire.rs`, `engine/remote.rs`, `engine/listener.rs`:
    - Add `Engine::{init_blob_upload, commit_blob_upload, get_blob_meta, create_blob_preview_token}` + `wire` operations with `NEEDS` permissions and `presented` verification.
    - Add streaming mTLS `Transport::send_streamed` (or chunked `UploadBlobChunk` ≤ 8 MiB) on `/engine/v1/blobs/stream/{blob_id}` so uploads >96 MiB never hit `OPERATION_LIMIT` / `HANDED_OVER_LIMIT`.
    - Add a dedicated **`Peer::Api`-only streaming mTLS preview endpoint** on `engine` (`/engine/v1/blobs/preview/{token}`, outside `Served` and `wire::OPERATIONS`) that verifies `engine`-HMAC-signed preview capability tokens and returns streaming `axum::body::Body` directly to `api` (without buffering `Bytes`, without requiring browser cookies on `wire::PRESENTED`, and keeping `Served::has_a_caller()` intact at `listener.rs:263`).
  - `crates/runtara-server/src/api/handlers/blobs.rs` (new) & `server.rs`: `POST /api/runtime/blobs/upload-init`, `PUT /api/runtime/blobs/{blobId}/content` (with `DefaultBodyLimit::disable()` + explicit streaming byte cap), `POST /api/runtime/blobs/{blobId}/commit`, `GET /api/runtime/blobs/{blobId}/preview-url`, and `RUNTARA_BLOB_PREVIEW_ORIGIN` preview router (`GET /blobs/preview/{token}`) with `X-Content-Type-Options: nosniff` + `CSP: sandbox; default-src 'none'`.
  - `crates/runtara-lisp-component/src/lib.rs`: Ensure `step_debug_end` preserves `BlobRef` objects untruncated while bounding oversized inline outputs.
- **Failure & Edge-Case Handling**:
  - Client under-declares size before presigned PUT → `HEAD` check at `commit` detects `actual_size != declared_size` or `> per_file_cap`, deletes object, releases reservation, returns HTTP 413.
  - Active/executable MIME (`text/html`, `image/svg+xml`, `application/xhtml+xml`) never redirects to raw presigned GET unless `response-content-disposition=attachment` is guaranteed; otherwise streams via `RUNTARA_BLOB_PREVIEW_ORIGIN`.
  - Split-role `api` ↔ `engine` upload >96 MiB completes with bounded memory without hitting `OPERATION_LIMIT`.
- **Verification / Acceptance Tests**:
  - Split-role (`Role::Api` + `Role::Engine` via `RemoteEngine`) test covering `upload-init` → streaming upload (>96 MiB / chunked) → `commit` → `preview-url` → `RUNTARA_BLOB_PREVIEW_ORIGIN` fetch with `presented` auth and `Permission` denial checks.
  - Header test verifying `X-Content-Type-Options: nosniff`, `CSP: sandbox; default-src 'none'`, and `Content-Disposition: attachment` for HTML/SVG blobs on `RUNTARA_BLOB_PREVIEW_ORIGIN`.

### Phase 3 — Zero-Copy Host-Mediated Streaming Bridges (HTTP, S3, SFTP) & Intake Offload
- **Touchpoints (`runtara`)**:
  - `crates/runtara-connections/src/sealed/mod.rs`, `seal-client`, `crates/runtara-component-host/src/outbound_http.rs`, & `crates/runtara-environment/src/outbound_http/mod.rs`: Extend `SealedCredentials` (`SendRequest`) and `OutboundHttpHost` to stream request bodies (with precomputed SHA-256 or `UNSIGNED-PAYLOAD` for SigV4) alongside response streaming (`request_streamed`), respecting `StreamLimits` and `max_bytes` while bypassing the 8 MiB `send_bounded` response cap and `Option<Vec<u8>>` request buffering.
  - `crates/runtara-sftp-contract/src/lib.rs`, `crates/runtara-sftp/src/transfer.rs`, `crates/runtara-server/src/api/services/sftp_host.rs`, `crates/agents/runtara-agent-sftp/src/lib.rs`: Add `transfer_to_blob` and `transfer_from_blob` over `POST /v1/connections/{connection_id}/sftp`, enforcing `LaunchSlot` `RunPermissions.connections` on the SFTP connection (while keeping `docs/sftp.md` `transfer_to_storage` dual-connection checks via `secondary_connection_id()`).
  - `crates/agents/runtara-agent-s3-storage/src/lib.rs`: Add `get-blob` and `put-blob` using `/v1/blobs/*` host streaming (lifting the 8 MiB / 16 MiB WASM ceiling and enforcing `RunPermissions.connections` on the explicit S3 connection).
  - `crates/agents/runtara-agent-http/src/lib.rs`: Add `download-to-blob` and `upload-from-blob` capabilities.
  - `crates/runtara-server/src/api/handlers/events.rs`, `server.rs`, & `engine/wire.rs` (`ASKED_BY_INTAKE`): Reorder `capture_http_event` to validate trigger + `webhook_verification::ByTrigger` **before** streaming multipart parts (disabling Axum's `DefaultBodyLimit` on the streaming intake path with explicit streaming byte caps for header-verified/unverified-hook multipart uploads, while buffering within `webhook_max_body_bytes()` for `fields`-verified triggers like `mailgun`); offload ≥ 256 KiB webhook bodies and multipart file attachments to `engine` via `ASKED_BY_INTAKE` (`OffloadIntakeBlob` / intake streaming mTLS), embedding pre-launch `BlobRef`s (`instance_id = NULL`) in `TriggerEvent.inputs` and binding `instance_id` atomically when `instances` is inserted at launch.
- **Failure & Edge-Case Handling**:
  - Mid-stream upstream stall or `max_bytes` overflow aborts S3 multipart / deletes partial scratch object and releases `tenant_blob_usage` reservation cleanly.
  - Unauthenticated or inactive webhook triggers (including unverified `fields`-verified multipart payloads exceeding `webhook_max_body_bytes()`) are rejected (401/404/400/413) before any multipart attachment bytes reach `engine` or `BlobStore`.
- **Verification / Acceptance Tests**:
  - End-to-end test inside `runtara-run` (`DEFAULT_MEMORY_MB = 256` MiB) streaming a >32 MiB file via `sftp/transfer-to-blob`, `s3/put-blob`, and `http/download-to-blob`, verifying SHA-256 match, constant host memory, and `CONNECTION_DENIED` when `RunPermissions.connections` omits the explicit SFTP/S3/HTTP connection (while passing with zero `.rt` permission edits when switching Tier 1 → Tier 2 `tenant_blob_config`).
  - Split-role `Role::Intake` test (no `RUNTARA_BLOB_STORE_URL`, no runtime DB) verifying header-signature and `mailgun` `fields`-verification ordering before multipart offload, and confirming `run_blobs.instance_id` starts `NULL` at queue admission and binds atomically at `trigger_worker` launch.

### Phase 4 — Enterprise BYO Storage Override, HITL Pinning, GC Worker, Replay & Dry-Run
- **Touchpoints (`runtara`)**:
  - `crates/runtara-server/migrations/20261216000000_tenant_blob_config.sql` (new forward migration in server DB with fail-closed RLS) + `scripts/roles/api-database-role.sql` + `docker-compose.roles.yml`: Store workspace `tenant_blob_config` (`platform_scratch` vs `byo_connection`, `bucket`, `prefix`, `ttl_policy`).
  - `crates/runtara-connections`: Add compiled `azure_blob_storage` (`azureSharedKey` / SAS presign) and `gcs` (service account / V4 signed URLs) alongside `s3_compatible` and `aws_credentials` in `extractors/connection_types.rs`, `static_registry.rs`, `sealed/policy.rs`, and `util/rate_limit_defaults.rs`; refresh `form_definition_snapshots`; extend `ServerStorageTransferBackend` / `BlobStore` adapters to support all four.
  - `crates/runtara-environment/src/blob_gc_worker.rs` (new) & `db_cleanup_worker.rs`:
    - `BlobGcWorker` running on `Role::Engine` (`tenant_scope::system` -> `scoped(tenant_id)`): sweeps expired `uploading` rows, unpinned expired `ready` rows (respecting BYO `ttl_policy`), and enforces the shared-`object_key` refcount invariant.
    - Pinning rule: never deletes blobs owned by `pending` / `running` / `suspended` instances; `db_cleanup_worker` unpins/marks blobs expired when terminal instances or purged generations are deleted.
  - `crates/runtara-server/src/engine.rs` (`replay`, `retry_instance`): Pin/validate referenced `BlobRef`s on `Engine::replay` (failing fast with `BLOB_EXPIRED` if missing) and manage step-level pinning across `retry_instance`.
  - `crates/runtara-component-host/src/dry_run/mod.rs` & `crates/runtara-dsl/src/lisp_steps/dry_run.rs`: Add `DryRunSetup.blob_fixtures`, `scalar_example("file")` mock `BlobRef` skeleton, and read-only `DryRunHost` blob isolation.
- **Failure & Edge-Case Handling**:
  - Multi-day parked HITL run (`suspended`) survives repeated `BlobGcWorker` sweeps; after HITL resume + completion, blobs expire after retention window.
  - Tenant switches `tenant_blob_config` from `platform_scratch` to BYO S3 mid-flight: existing `BlobRef`s resolve via stored `run_blobs.storage_kind`/`connection_id`, new blobs write to BYO S3, zero `.rt` edits.
  - Shared `object_key` (if enabled) uses a per-`(tenant_id, sha256)` advisory lock across both the zero-reference DB check and `object_store::delete` (or unique `<tenant_segment>/blobs/<blob_id>` keys + `run_blob_pins` join table so objects are never shared across mutable rows).
- **Verification / Acceptance Tests**:
  - Parked HITL (`wf/wait-for-signal` → `suspended`) + `BlobGcWorker` test proving retention while suspended and deletion after terminal completion + age-out.
  - `e2e/test_served_tenants.sh` run as non-superuser role confirming fail-closed RLS on `run_blobs`, `tenant_blob_usage`, and `tenant_blob_config`.
  - `roles::tests::the_compose_overlay_grants_what_the_role_files_grant` passes.
  - `DryRunHost` test with `blob_fixtures` and mock `BlobRef` outputs confirming zero mutation of production `run_blobs`.

### Phase 5 — Native Document / PDF Support in `runtara-ai` / `runtara-agent-ai-tools` & Bounded PDF Tooling
- **Touchpoints (`runtara`)**:
  - `crates/runtara-ai/src/features.rs`, `message.rs`, `providers/{anthropic,gemini,openai,bedrock}.rs`: Add `Feature::Document` and `UserContent::Document(DocumentRef)`; implement provider-specific native document blocks and Files API / `s3Location` selection against verified limits (Anthropic 100–600 pages / 128 MB, Gemini 50 MB / 1,000 pages, OpenAI 100 pages / ~32–50 MB, Bedrock 4.5 MB / 5 docs inline or `s3Location`).
  - `crates/runtara-component-host` / `crates/runtara-workflow-api`: Host-side AI blob hydration so `runtara-agent-ai-tools` submits `BlobRef` handles and the host injects base64 or uploads to provider Files API via `seal` without buffering PDFs in WASM.
  - `crates/agents/runtara-agent-ai-tools/src/lib.rs`: Add document-capable analysis/extraction capabilities accepting `BlobRef` (and updating `runtara-agent-bundle-emit/tests/expanded_schema_digests.txt`).
  - Optional `crates/agents/runtara-agent-pdf` (or capabilities on `runtara-agent-utils` backed by a bounded host-side PDF service registered in `runtara-agent-bundle-emit`): `pdf/inspect` (page count, size), `pdf/split-pages` (`BlobRef` → `Vec<BlobRef>`), `pdf/extract-text`, `pdf/render-pages`, executing outside `runtara-run` guest memory under strict page/CPU/memory/output caps.
- **Failure & Edge-Case Handling**:
  - Sending a >4.5 MB PDF to Bedrock `source.bytes` fails cleanly with a structured permanent error (`AI_DOCUMENT_TOO_LARGE`) recommending `pdf/split-pages` or `s3Location`, rather than failing mid-request or overflowing WASM memory.
  - Corrupt/encrypted/zip-bomb PDFs hit worker CPU/memory/page caps (`MAX_PDF_PAGES = 1,000`, worker `rlimit` + timeout) without crashing the `engine` process.
- **Verification / Acceptance Tests**:
  - `runtara-ai` conformance & serialization tests (`Feature::Document`, `UserContent::Document`, all four provider payload builders).
  - `cargo test -p runtara-agent-bundle-emit` (`UPDATE_SCHEMA_DIGESTS=1` updated) and `scripts/build-agent-components.sh`.
  - Integration test: 20 MiB multi-page PDF uploaded as `BlobRef` → `pdf/split-pages` → routed to mock Anthropic/OpenAI/Gemini/Bedrock endpoints via host hydration under 256 MiB WASM guest limit.
