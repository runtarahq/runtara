# Documents for models, in `runtara-ai`

A model reads a document the way it reads text: through `runtara-ai`, from a
provider's own request built by that provider's code. The document is a
`BlobRef` (`docs/blobref.md`). Its bytes never enter the guest and never
enter a checkpoint. The host fills them into the request at the moment it
is sent.

This replaced a host-side `analyze-document` (`POST /v1/blobs/ai-document`),
which built each provider's request in the server, apart from `runtara-ai`.

Where it lives:

| Part | Where |
|---|---|
| The marker and filling it in | `runtara-dsl/src/blob_ref.rs` (`blob_base64_marker`, `splice_blob_base64`) |
| The request naming its blobs | `runtara-workflow-api` `OutboundMeta.blobs`; `runtara-http` `RequestBuilder::blobs` |
| Native blocks, media types, limits | `runtara-ai/src/documents.rs`, used by each provider's `build_request_body` |
| The host filling them in | `runtara-component-host` `ApiLaunches::fill_blobs`, through `BlobHost::read` |
| The capabilities | `runtara-agent-ai-tools`: `analyze-document`, `chat-turn`'s `documents` |

## What Runtara does not do

Runtara does not parse, split, render or OCR documents. Providers read PDFs
and images natively, scans included. A document a provider cannot take (too
large, too many pages, a type it does not read) fails before it is sent, with
a permanent error that says which limit it hit. Processing a document
further belongs to the provider, or to an integration of the tenant's
choosing in runtara-integrations, not to the platform.

## How the bytes reach the provider

1. **The guest builds the request** with `runtara-ai`, as for any completion.
   A `UserContent::Document` part becomes the provider's native block:

   | Provider | PDF | Images |
   |---|---|---|
   | Anthropic | `{"type":"document","source":{"type":"base64","media_type":"application/pdf","data":<blob>}}` | `{"type":"image","source":{"type":"base64",…}}` |
   | OpenAI, OpenAI-compatible | `{"type":"file","file":{"filename":…,"file_data":"data:application/pdf;base64,<blob>"}}` | `{"type":"image_url","image_url":{"url":"data:<type>;base64,<blob>"}}` |
   | Gemini | `{"inline_data":{"mime_type":"application/pdf","data":<blob>}}` | the same, with the image's type |
   | Bedrock (Converse) | `{"document":{"format":"pdf","name":…,"source":{"bytes":<blob>}}}` | `{"image":{"format":…,"source":{"bytes":<blob>}}}` |
   | Mistral | not offered (`Feature::Document` is false) | |

   Where `<blob>` stands, the body carries a marker,
   `runtara-blob-base64:<blob id>`, inside the JSON string.

2. **The request names the blobs it carries.** `OutboundMeta` gains
   `blobs: Vec<String>`. `runtara-http`'s `RequestBuilder` has
   `.blobs(…)`, and each provider sets it from the request's document parts.
   The native (non-WASM) backend refuses such a request: only the host can
   fill it.

3. **The host fills them in** (`runtara-component-host`, `ApiLaunches::http`),
   before the request goes to seal:
   - only for a connection destination, after `check_connection_permission`,
     as for any connection call;
   - each named blob is resolved under the run's tenant through `BlobHost`
     (`read(ctx, blob_id, max_bytes)`), must be readable, and the blobs of a
     request together must be within `RUNTARA_AI_DOCUMENT_MAX_BYTES`
     (default 32 MiB);
   - a refusal reaches the guest as a 4xx answer (403 for a destination
     that is not a connection, 404 for a blob it cannot read, 413 over the
     cap, 422 for a named blob the body does not carry), which `runtara-ai`
     reports as permanent;
   - every marker of a named blob is replaced by the blob's base64 (an
     alphabet that is safe inside a JSON string); a named blob whose marker
     isn't in the body fails the call, and a marker of a blob that wasn't
     named stays as it is, plain text.

   The host knows blobs, not providers: it never reads the body's structure.
   The answer comes back unchanged and `runtara-ai` parses it.

4. **A dry run** reads its blob fixtures (`DryRunBlobFixture.content_base64`)
   through the same `BlobHost::read`, so a mocked provider sees a real body.

## Limits, checked before sending

`DocumentRef` carries the blob's `size_bytes` and `content_type` (from the
`BlobRef`). Each provider checks its own limits and media types in
`runtara-ai`, before the request is built:

| Provider | Types | Size | Count |
|---|---|---|---|
| Anthropic | PDF; JPEG, PNG, GIF, WebP | a 32 MB request, base64 included; 5 MB an image | 100 images |
| OpenAI | PDF; JPEG, PNG, GIF, WebP | 32 MB of files a request; 20 MB an image | — |
| OpenAI-compatible | as OpenAI | its operator's own: not checked | — |
| Gemini | PDF, plain text; JPEG, PNG, WebP, HEIC, HEIF | a 20 MB request, base64 included | — |
| Bedrock | PDF, CSV, DOC(X), XLS(X), HTML, TXT, MD; JPEG, PNG, GIF, WebP | 4.5 MB a document, 3.75 MB an image | 5 documents, 20 images |
| Mistral | not offered | | |

Figures are the providers' published limits for inline data, kept in one
table (`documents.rs`, `limits`); revise them there when a provider changes
its own. A type or size outside them fails with
`AI_TOOLS_UNSUPPORTED_FEATURE` or `AI_DOCUMENT_TOO_LARGE`, both permanent.
Page limits are the provider's to enforce: Runtara does not count pages.

## Capabilities

- **`ai-tools/analyze-document`**, in the guest: `document` or `documents`
  (BlobRefs: PDFs or images), `prompt`, `system_prompt`, `model`,
  `output_schema`, `max_tokens`, `temperature`, `timeout_ms`. It is one
  completion through `run_completion_async`, whose prompt message holds the
  document parts and then the prompt (`CompletionInvokeRequest.documents`).
  A document is a whole BlobRef, never a bare id: its type and size are what
  the limits are checked against. With `output_schema`, the answer is asked for natively and
  validated (`structured_response`), as in `chat-turn`. Errors are mapped by
  `completion_error`: refused and invalid are permanent, throttled and failed
  are transient. `usage` is `runtara_ai::Usage`.
- **`ai-tools/chat-turn`** takes `documents` for the first turn. They join
  the first user message, and stay in `chat_history` as `DocumentRef`s, so
  every turn sends them again (see "Later").
- **`ai-tools/vision-to-text`** is unchanged (base64 or a URL). An image
  that is a blob is read with `analyze-document`, which takes images too.

## Images a model makes

`ai-tools/image-generation` and `vision-to-image` store the image they get
as a blob of the run (`POST /v1/blobs`, `BlobHost::put`) and answer its
BlobRef as `image`, not its bytes: a step's output and its checkpoint carry
a reference, and the image can be passed on (to `analyze-document`, an
upload, a reply). Where the host keeps no blobs, the image stays inline in
`image_data`.

## Removed

- `POST /v1/blobs/ai-document`, `BlobAiDocumentRequest`/`Input`/`Response`,
  the SDK's `blob_ai_document`, `BlobHost::ai_document` and its server and
  dry-run implementations, and `ai-tools`' dependencies on the workflow API
  and SDK.
- `DocumentRef.page_range`: no provider takes a page range for an inline
  document, and Runtara does not split.
- The PDF utilities (`/v1/blobs/pdf`, `pdf_ops.rs`, `runtara-agent-pdf`):
  already removed.

## Later

- **Provider file APIs.** A document sent on many turns is uploaded once
  (Anthropic Files, OpenAI `/v1/files`, Gemini Files) and named by its file id
  afterwards. The upload is built by `runtara-ai` too, with the whole blob as
  the body: the same splice, for the whole body rather than a marker.
- **Larger Bedrock documents** through `s3Location`, when the tenant's blob
  storage is its own S3 bucket in the model's account.

## Tests

- `runtara-dsl` (`blob_ref.rs`, `splice_tests`): a marker filled in, one id
  not taken for the start of another, a named blob the body lacks refused.
- `runtara-ai` (`documents.rs`): each provider's native block with the
  marker, images as image blocks, a type a provider does not read and the
  Bedrock and request limits refused before sending.
- `runtara-component-host`: `the_host_fills_the_blobs_a_request_names_into_its_body`
  (filled in; public destination, unreadable blob and missing marker
  refused, and nothing sent); the dry-run host reading a fixture.
- `runtara-agent-ai-tools`: `analyze-document`'s answer validated against its
  schema; a BlobRef parsed with its type and size; document errors permanent
  with their own codes.

- `e2e/test_ai_providers_live.py`, group `documents` (run by hand, with a
  provider's credentials): blobs uploaded through the API, then
  `analyze-document` on an image (plain and with a schema) and on a PDF
  invoice, `chat-turn` with a document kept in its history by reference, a
  type the provider does not read refused before sending, and a bare blob id
  refused. Run on 2026-12-16 against a local llama.cpp server (an
  OpenAI-compatible connection, a vision model): all pass but the PDF, which
  llama.cpp answers `400 unsupported content[].type`; it reads no PDFs, so
  such a server names `document-pdf` in `AI_LIVE_COMPATIBLE_LACKS`.

  Run the same day against Gemini (its default model): every case passes,
  the PDF invoice's number and total extracted into the schema.

Not yet: a run against Anthropic, OpenAI or Bedrock themselves, and a dry run
with a mocked provider receiving a filled-in body.
