#!/usr/bin/env python3
"""The AI Tools agent against the providers' real APIs.

The conformance suite (`runtara-ai`'s `conformance.rs`) checks every provider
against answers written from its documentation. This runs the same calls
against the real APIs, through a running server: a sealed connection, the
`ai-tools` component, and the outbound path. A provider runs when its
credentials are given and is skipped otherwise; nothing runs with none.

It is run by hand. CI and `run_all.sh` do not run it: they have no
provider's credentials, and a provider's answers are no CI's to wait on.
What it finds becomes a case of the conformance suite, which CI does run,
from the provider's recorded answer (`runtara-ai/fixtures/recorded`).

Each provider is enabled by a file (never printed or logged):

    AI_LIVE_OPENAI       OpenAI API key
    AI_LIVE_MISTRAL      Mistral API key
    AI_LIVE_ANTHROPIC    Anthropic API key
    AI_LIVE_GEMINI       Gemini API key
    AI_LIVE_COMPATIBLE   {"base_url": ..., "api_key": ...} of an
                         OpenAI-compatible API; AI_LIVE_COMPATIBLE_MODEL names
                         its model (it has no default)
    AI_LIVE_BEDROCK      {"aws_access_key_id": ..., "aws_secret_access_key":
                         ..., "aws_region": ...}
    AI_LIVE_BEDROCK_API_KEY  {"api_key": ..., "region": ...} of a Bedrock API
                         key (a bare key is for us-east-1)

What a model can do is not always known before it is asked: an
OpenAI-compatible server embeds only if started to (llama.cpp's
`--embeddings`), and on Bedrock structured output is some models' alone.
AI_LIVE_<PROVIDER>_LACKS names, comma-separated, what the model or server
lacks (capability ids, or `structured-output`): for those the provider's own
refusal is expected instead of an answer.

A file holding a JSON object is the connection's parameters; any other
holds the API key alone. AI_LIVE_ONLY names the groups of cases to run
(text, chat, vision, documents, images), comma-separated; all run without
it. The documents group uploads a PNG, a PDF and a CSV as blobs and has the
model read them (`docs/ai-documents.md`); a server that cannot read PDFs
(llama.cpp's, for one) names `document-pdf` in AI_LIVE_<PROVIDER>_LACKS. AI_LIVE_<PROVIDER>_MODEL names the model its calls
use instead of the connection's default (an OpenAI-compatible API has none). AI_LIVE_IMAGES=1 also generates images (billed per
image); without it only the refusals of providers that cannot are checked.

RUNTARA_API_URL defaults to http://127.0.0.1:7041/api/runtime; the server
must accept calls without a token (AUTH_PROVIDER=local) and reach the
providers' hosts. Exits 1 if any case fails.
"""

import base64
import json
import os
import re
import struct
import sys
import time
import urllib.error
import urllib.request
import uuid
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import sealed_connection  # noqa: E402

BASE = os.environ.get("RUNTARA_API_URL", "http://127.0.0.1:7041/api/runtime").rstrip("/")
RUN = uuid.uuid4().hex[:8]
IMAGES = os.environ.get("AI_LIVE_IMAGES") == "1"

# name, integration id, the variable naming its credentials, and the
# capabilities its connections cannot serve (runtara-ai's `features`).
PROVIDERS = [
    ("openai", "openai_api_key", "AI_LIVE_OPENAI", set()),
    ("mistral", "mistral_api_key", "AI_LIVE_MISTRAL", {"image-generation", "vision-to-image"}),
    ("anthropic", "anthropic_api_key", "AI_LIVE_ANTHROPIC",
     {"embed-text", "image-generation", "vision-to-image"}),
    ("gemini", "gemini_api_key", "AI_LIVE_GEMINI", set()),
    ("openai-compatible", "openai_compatible", "AI_LIVE_COMPATIBLE", set()),
    ("bedrock", "aws_credentials", "AI_LIVE_BEDROCK", {"image-generation", "vision-to-image"}),
    ("bedrock-api-key", "bedrock_api_key", "AI_LIVE_BEDROCK_API_KEY",
     {"image-generation", "vision-to-image"}),
]
# The implementation each serves, and one it does not.
SERVED_BY = {
    "openai_api_key": "openai", "mistral_api_key": "openai", "openai_compatible": "openai",
    "anthropic_api_key": "anthropic", "gemini_api_key": "gemini", "aws_credentials": "bedrock",
    "bedrock_api_key": "bedrock",
}


# --------------------------------------------------------------------- API


def call(method, path, body=None, timeout=300):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        BASE + path, data=data, method=method, headers={"Content-Type": "application/json"}
    )
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return response.status, json.loads(response.read() or b"null")
    except urllib.error.HTTPError as error:
        raw = error.read()
        try:
            return error.code, json.loads(raw)
        except ValueError:
            return error.code, raw.decode(errors="replace")


def credentials(variable):
    """The connection parameters a provider's file holds, or None."""
    path = os.environ.get(variable)
    if not path:
        return None
    text = open(os.path.expanduser(path)).read().strip()
    try:
        parameters = json.loads(text)
    except ValueError:
        parameters = None
    return parameters if isinstance(parameters, dict) else {"api_key": text}


def create_connection(name, integration, parameters):
    body = {
        "title": f"ai-live-{name}-{RUN}",
        "integrationId": integration,
        "connectionParameters": parameters,
    }
    status, raw = sealed_connection.save(sealed_connection.Api(BASE, [], 120), body)
    if status >= 300:
        # The refusal names the field, never its value.
        raise SystemExit(f"{name}: saving its connection failed: HTTP {status}: {raw[:400]}")
    return json.loads(raw)["connectionId"]


def delete_connection(connection_id):
    call("DELETE", f"/connections/{connection_id}")


def upload_blob(filename, content_type, data):
    """A committed blob of the tenant, as its BlobRef."""
    status, init = call("POST", "/blobs/upload-init", {
        "filename": filename, "contentType": content_type, "sizeBytes": len(data)})
    if status >= 300:
        raise SystemExit(f"blob upload-init failed: HTTP {status}: {init}")
    url = init["uploadUrl"]
    if not url.startswith("http"):
        url = BASE.split("/api/runtime")[0] + url
    request = urllib.request.Request(
        url, data=data, method="PUT", headers={"Content-Type": content_type})
    with urllib.request.urlopen(request, timeout=60) as response:
        response.read()
    status, blob = call("POST", f"/blobs/{init['blobId']}/commit")
    if status >= 300:
        raise SystemExit(f"blob commit failed: HTTP {status}: {blob}")
    return blob


def capability(connection_id, capability_id, input):
    """(output, None) or (None, (code, message))."""
    for _ in range(10):
        status, answer = call(
            "POST",
            f"/agents/ai-tools/capabilities/{capability_id}/test",
            {"input": input, "connectionId": connection_id},
        )
        # The test endpoint's own limit (not the provider's): it says how
        # long to wait.
        if status != 429 or not isinstance(answer, dict):
            break
        wait = re.search(r"Wait ([0-9.]+)s", answer.get("message") or "")
        time.sleep(float(wait.group(1)) + 0.1 if wait else 1.0)
    if not isinstance(answer, dict):
        return None, ("HTTP", f"{status}: {answer}")
    if answer.get("success") is False or answer.get("error"):
        error = answer.get("error") or ""
        if isinstance(error, dict):
            return None, (error.get("code", ""), json.dumps(error)[:600])
        code, _, message = str(error).partition(":")
        return None, (code.strip(), str(error)[:600])
    if status >= 300:
        return None, ("HTTP", f"{status}: {json.dumps(answer)[:600]}")
    output = answer.get("output", answer.get("result", answer.get("data", answer)))
    return output, None


# --------------------------------------------------------------- the cases


def red_png(size=32):
    """A square of pure red, as a PNG."""
    def chunk(kind, data):
        return (struct.pack(">I", len(data)) + kind + data
                + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF))
    row = b"\x00" + b"\xff\x00\x00" * size
    return (b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(row * size))
            + chunk(b"IEND", b""))


def invoice_pdf():
    """A one-page PDF whose text is an invoice number and a total."""
    text = b"BT /F1 24 Tf 72 700 Td (INVOICE 4711) Tj 0 -40 Td (TOTAL 42.00 EUR) Tj ET"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
        b"/Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        b"<< /Length %d >>\nstream\n" % len(text) + text + b"\nendstream",
    ]
    out, offsets = b"%PDF-1.4\n", []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += b"%d 0 obj\n" % number + body + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    out += b"".join(b"%010d 00000 n \n" % offset for offset in offsets)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref)
    return out


ORDER_TOOL = {
    "name": "order_status",
    "description": "Look up the status of an order by its number.",
    "parameters": {
        "type": "object",
        "properties": {"order": {"type": "string", "description": "The order number"}},
        "required": ["order"],
    },
}
CAPITAL = {
    "type": "object",
    "properties": {"city": {"type": "string"}, "country": {"type": "string"}},
    "required": ["city", "country"],
    "additionalProperties": False,
}


class Provider:
    def __init__(self, name, integration, variable, connection_id, unsupported):
        self.name = name
        self.integration = integration
        self.connection_id = connection_id
        self.unsupported = unsupported
        self.model = os.environ.get(f"{variable}_MODEL")
        lacks = os.environ.get(f"{variable}_LACKS", "")
        self.lacks = {name.strip() for name in lacks.split(",") if name.strip()}
        self.results = []

    def run(self, capability_id, input):
        # The model named is a chat model: embeddings and images keep the
        # connection's default for theirs.
        chat = capability_id not in ("embed-text", "image-generation", "vision-to-image")
        if self.model and chat and "model" not in input:
            input = {**input, "model": self.model}
        return capability(self.connection_id, capability_id, input)

    def check(self, case, ok, detail=""):
        self.results.append((case, ok, detail))
        print(f"  {'PASS' if ok else 'FAIL'} {case}" + (f": {detail}" if detail and not ok else ""))

    def expect(self, case, capability_id, input, test):
        """Run a case; `test(output)` returns None, or what is wrong."""
        if capability_id in self.unsupported:
            return self.refused(case, capability_id, input)
        if capability_id in self.lacks or ("output_schema" in input and "structured-output" in self.lacks):
            return self.lacking(case, capability_id, input)
        output, error = self.run(capability_id, input)
        if error:
            self.check(case, False, f"{error[0]}: {error[1]}")
            return None
        try:
            wrong = test(output)
        except Exception as failure:  # an answer of an unexpected shape
            wrong = f"{type(failure).__name__}: {failure}: {json.dumps(output)[:400]}"
        self.check(case, wrong is None, wrong or "")
        return output if wrong is None else None

    def lacking(self, case, capability_id, input):
        """What the model or server cannot do: the provider's own refusal,
        with the status it answered (unit tests hold which are not retried)."""
        _, error = self.run(capability_id, input)
        ok = error is not None and any(
            f"{word} {status}" in error[1]
            for word in ("HTTP", "returned") for status in (400, 404, 405, 501))
        self.check(f"{case} (refused by the provider: it lacks it)", ok, f"{error}")
        return None

    def refused(self, case, capability_id, input):
        _, error = self.run(capability_id, input)
        ok = error is not None and error[0] == "AI_TOOLS_UNSUPPORTED_FEATURE"
        self.check(f"{case} (refused: unsupported)", ok, f"{error}" if not ok else "")
        return None


def contains(text, *words):
    text = (text or "").lower()
    missing = [word for word in words if word.lower() not in text]
    return None if not missing else f"{missing} not in {text[:300]!r}"


def text_cases(p):
    p.expect("text-completion, nothing but a prompt", "text-completion",
             {"prompt": "Reply with one short sentence about the sea."},
             lambda out: None if out["text"].strip() and out["usage"]["totalTokens"] > 0
             else f"empty text or usage: {out}")
    p.expect("text-completion follows its system prompt", "text-completion",
             {"system_prompt": "Whatever you are asked, answer with the single word PINEAPPLE.",
              "prompt": "What is the capital of France?"},
             lambda out: contains(out["text"], "pineapple"))
    p.expect("text-completion with an output schema", "text-completion",
             {"prompt": "Which city is the capital of Poland?", "output_schema": CAPITAL},
             lambda out: contains(out["structured_output"]["city"], "warsaw")
             if isinstance(out.get("structured_output"), dict)
             else f"no structured output: {out}")

    other = "bedrock" if SERVED_BY[p.integration] != "bedrock" else "openai"
    _, error = p.run("text-completion", {"provider": other, "prompt": "hi"})
    p.check("a provider not the connection's is refused",
            error is not None and error[0] == "AI_TOOLS_PROVIDER_MISMATCH", f"{error}")

    _, error = p.run("text-completion", {"model": f"no-such-model-{RUN}", "prompt": "hi"})
    p.check("an unknown model is the provider's refusal, with its status",
            error is not None and "INVALID_RESPONSE" not in error[0]
            and any(str(code) in error[1] for code in (400, 403, 404, 422)), f"{error}")


def chat_cases(p):
    history = [
        {"role": "user", "content": [{"type": "text", "text": "My order number is 4711."}]},
        {"role": "assistant", "content": [{"text": "Noted: order 4711."}]},
    ]
    p.expect("chat-completion remembers its history", "chat-completion",
             {"system_prompt": "You are an order desk. Be brief.",
              "user_prompt": "What is my order number? Answer with the number only.",
              "chat_history": history},
             lambda out: contains(json.dumps(out), "4711"))

    first = p.expect("chat-turn asks for a tool", "chat-turn",
                     {"system_prompt": "You answer questions about orders. Always look orders up "
                                       "with the order_status tool; never guess.",
                      "user_prompt": "What is the status of order 4711?",
                      "tools": [ORDER_TOOL]},
                     lambda out: None if out["action"] == "tools"
                     and out["tool_calls"][0]["name"] == "order_status"
                     and "4711" in json.dumps(out["tool_calls"][0]["arguments"])
                     else f"no order_status call: {json.dumps(out)[:400]}")
    if first:
        call_id = first["tool_calls"][0]["tool_call_id"]
        p.expect("chat-turn answers from the tool's result", "chat-turn",
                 {"system_prompt": "You answer questions about orders. Always look orders up "
                                   "with the order_status tool; never guess.",
                  "user_prompt": "What is the status of order 4711?",
                  "tools": [ORDER_TOOL],
                  "chat_history": first["chat_history"],
                  "iterations": first["iterations"],
                  "tool_call_log": first["tool_call_log"],
                  "pending_tool_results": [
                      {"tool_call_id": call_id,
                       "content": {"order": "4711", "status": "shipped", "carrier": "DHL"}}]},
                 lambda out: contains(json.dumps(out["response"]), "shipped")
                 if out["action"] == "complete"
                 else f"not complete: {json.dumps(out)[:400]}")

    p.expect("chat-turn with an output schema", "chat-turn",
             {"system_prompt": "Answer in the requested structure.",
              "user_prompt": "Which city is the capital of Poland?",
              "output_schema": CAPITAL},
             lambda out: contains(out["response"]["city"], "warsaw")
             if out["action"] == "complete" and isinstance(out.get("response"), dict)
             else f"no structured response: {json.dumps(out)[:400]}")

    messages = []
    for n in range(6):
        messages.append({"role": "user", "content": [{"type": "text", "text": f"Note {n}: pallet {n} is in bay {n + 10}."}]})
        messages.append({"role": "assistant", "content": [{"text": f"Noted pallet {n}."}]})
    p.expect("summarize-memory compacts what is over the limit", "summarize-memory",
             {"max_messages": 4, "state": {"chat_history": messages}},
             lambda out: None if len(out["state"]["chat_history"]) < len(messages)
             else f"not compacted: {len(out['state']['chat_history'])} messages")


def vision_and_embedding_cases(p):
    p.expect("vision-to-text reads an image", "vision-to-text",
             {"prompt": "What single colour fills this image? Answer with one word.",
              "image_data": base64.b64encode(red_png()).decode()},
             lambda out: contains(out["text"], "red"))
    p.expect("embed-text embeds every text alike", "embed-text",
             {"texts": ["a red apple", "a green pear"]},
             lambda out: None if len(out["embeddings"]) == 2
             and len(out["embeddings"][0]) == len(out["embeddings"][1]) > 0
             else f"embeddings: {json.dumps(out)[:300]}")


INVOICE = {
    "type": "object",
    "properties": {"invoice_number": {"type": "string"}, "total": {"type": "number"}},
    "required": ["invoice_number", "total"],
    "additionalProperties": False,
}
COLOUR = {
    "type": "object",
    "properties": {"colour": {"type": "string"}},
    "required": ["colour"],
    "additionalProperties": False,
}


def document_cases(p):
    """Documents the provider reads itself, from blobs the host fills in."""
    if "analyze-document" in p.unsupported:
        return p.refused("analyze-document", "analyze-document",
                         {"prompt": "hi", "document": upload_blob("red.png", "image/png", red_png())})
    png = upload_blob("red.png", "image/png", red_png())
    pdf = upload_blob("invoice.pdf", "application/pdf", invoice_pdf())
    csv = upload_blob("rows.csv", "text/csv", b"a,b\n1,2\n")

    p.expect("analyze-document reads an image blob", "analyze-document",
             {"prompt": "What single colour fills this image? Answer with one word.",
              "document": png},
             lambda out: contains(out["text"], "red"))
    p.expect("analyze-document answers an image in its schema", "analyze-document",
             {"prompt": "What single colour fills this image?", "document": png,
              "output_schema": COLOUR},
             lambda out: contains(out["structured_output"]["colour"], "red"))

    pdf_case = {"prompt": "Read this invoice.", "document": pdf, "output_schema": INVOICE}
    if "document-pdf" in p.lacks:
        _, error = p.run("analyze-document", pdf_case)
        p.check("analyze-document on a PDF (refused by the provider: it lacks it)",
                error is not None and error[0] not in ("AI_STRUCTURED_OUTPUT_INVALID",),
                f"{error}")
    else:
        p.expect("analyze-document extracts a PDF invoice", "analyze-document", pdf_case,
                 lambda out: None if "4711" in str(out["structured_output"]["invoice_number"])
                 and abs(float(out["structured_output"]["total"]) - 42.0) < 0.01
                 else f"wrong extraction: {out['structured_output']}")

    p.expect("chat-turn reads a document with its first turn", "chat-turn",
             {"system_prompt": "Be brief.",
              "user_prompt": "What single colour fills the image? Answer with one word.",
              "documents": [png]},
             lambda out: contains(json.dumps(out["response"]), "red")
             if out["action"] == "complete"
             and any(part.get("type") == "document"
                     for message in out["chat_history"] for part in message.get("content", [])
                     if isinstance(part, dict))
             else f"no answer, or the document left the history: {json.dumps(out)[:500]}")

    _, error = p.run("analyze-document", {"prompt": "Sum column b.", "document": csv})
    takes_csv = SERVED_BY[p.integration] in ("bedrock",)
    if takes_csv:
        p.check("analyze-document reads a CSV", error is None, f"{error}")
    else:
        p.check("a type the provider does not read is refused before sending",
                error is not None and error[0] == "AI_TOOLS_UNSUPPORTED_FEATURE", f"{error}")

    _, error = p.run("analyze-document", {"prompt": "hi", "document": png["$runtaraBlob"]})
    p.check("a bare blob id is not a document",
            error is not None and error[0] == "INVALID_BLOB_REF", f"{error}")


IMAGE_MAGIC = {b"\x89PNG": "image/png", b"\xff\xd8\xff": "image/jpeg", b"RIFF": "image/webp"}


def an_image(out):
    """None if `out` carries a decodable image of the type it says."""
    data = base64.b64decode(out.get("image_data") or "", validate=False)
    kind = next((mime for magic, mime in IMAGE_MAGIC.items() if data.startswith(magic)), None)
    if kind is None or len(data) < 1000:
        return f"no image: {len(data)} bytes, starting {data[:8]!r}; fields {sorted(out)}"
    if out.get("mime_type") and out["mime_type"] != kind:
        return f"mime_type {out['mime_type']} but the bytes are {kind}"
    return None


def image_cases(p):
    """Generating and editing images (billed per image: only with
    AI_LIVE_IMAGES=1); a provider that cannot is refused either way."""
    prompt = {"prompt": "A plain red square on a white background."}
    if "image-generation" in p.unsupported:
        p.refused("image-generation", "image-generation", prompt)
    elif IMAGES:
        p.expect("image-generation makes an image", "image-generation",
                 {**prompt, "width": 1024, "height": 1024}, an_image)
    edit = {"prompt": "Make the square blue.", "image_data": base64.b64encode(red_png(256)).decode()}
    if "vision-to-image" in p.unsupported:
        p.refused("vision-to-image", "vision-to-image", edit)
    elif IMAGES:
        p.expect("vision-to-image edits an image", "vision-to-image", edit, an_image)


GROUPS = {
    "text": text_cases,
    "chat": chat_cases,
    "vision": vision_and_embedding_cases,
    "documents": document_cases,
    "images": image_cases,
}
# AI_LIVE_ONLY=images (comma-separated groups) runs those alone.
ONLY = {group.strip() for group in os.environ.get("AI_LIVE_ONLY", "").split(",") if group.strip()}


def main():
    providers = []
    for name, integration, variable, unsupported in PROVIDERS:
        parameters = credentials(variable)
        if parameters is None:
            print(f"SKIP {name}: {variable} is not set")
            continue
        providers.append((name, integration, variable, parameters, unsupported))
    if not providers:
        print("No provider's credentials given: nothing ran.")
        return 0

    failed = 0
    for name, integration, variable, parameters, unsupported in providers:
        print(f"=== {name}")
        connection_id = create_connection(name, integration, parameters)
        p = Provider(name, integration, variable, connection_id, unsupported)
        try:
            for group, cases in GROUPS.items():
                if not ONLY or group in ONLY:
                    cases(p)
        finally:
            delete_connection(connection_id)
        bad = [case for case, ok, _ in p.results if not ok]
        print(f"--- {name}: {len(p.results) - len(bad)}/{len(p.results)} passed")
        failed += len(bad)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
