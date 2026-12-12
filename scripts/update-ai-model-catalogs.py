#!/usr/bin/env python3
"""Refreshes the AI model catalogs from the providers' own model lists.

Writes `crates/runtara-ai/src/providers/<provider>_models.generated.json`, the
catalogs `GET /api/runtime/metadata/llm-models` serves and the default models
are checked against, for each provider whose credentials are given; the
others are left as they are. Credentials are named as the live suite names
them (`e2e/test_ai_providers_live.py`), by files never printed:

    AI_LIVE_OPENAI, AI_LIVE_ANTHROPIC, AI_LIVE_GEMINI, AI_LIVE_MISTRAL
                             an API key
    AI_LIVE_BEDROCK_API_KEY  {"api_key": ..., "region": ...} of a Bedrock API
                             key (a bare key is for us-east-1)

A provider's list holds every model its key may reach: chat, audio, images,
embeddings, dated snapshots. A model is listed here if it is a chat model by
its kind and name, and if it answers a chat call as runtara makes it (a few
tokens: the API runtara speaks, not the provider's newest). On Bedrock a
model is also asked to use a tool and to answer to a schema, the catalog's
`supportsToolUse` and `supportsStructuredOutput`; one the account may not
call yet (a model's use-case form, access not granted) is listed as it is
named, unverified.

Which models are recommended for an AI agent is decided here, in
RECOMMENDED, not by the lists: each must still answer, or nothing is
written. A provider's default model (runtara-ai's `defaults.rs`) is one of
them, which `defaults.rs`' tests hold the catalogs to.

Run by hand, before a release or when a provider's models change:

    AI_LIVE_OPENAI=~/.config/openai.key ... python3 scripts/update-ai-model-catalogs.py
"""

import datetime
import json
import os
import re
import sys
import time
import urllib.error
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "crates", "runtara-ai", "src", "providers")

RECOMMENDED = {
    "openai": ["gpt-5.5", "gpt-5.4", "gpt-5.4-mini"],
    "anthropic": ["claude-sonnet-5-5", "claude-haiku-5-5"],
    "gemini": ["gemini-3.6-flash", "gemini-3.5-flash-lite"],
    "mistral": ["mistral-large-latest", "mistral-medium-latest", "mistral-small-latest"],
    "bedrock": ["global.anthropic.claude-sonnet-4-6", "global.amazon.nova-2-lite-v1:0"],
}

# Kinds that are not chat models, by name.
NOT_CHAT = re.compile(
    r"transcribe|tts|audio|realtime|live|image|banana|embed|moderation|whisper|"
    r"search|ocr|lyria|robotics|computer-use|aqa|genie|deep-research|antigravity|"
    r"codex|-pro(-|$)|fim|vibe-cli|healthcare|customtools|rerank|translate|decision"
)
DATED = re.compile(r"-\d{4}-\d{2}-\d{2}$|-\d{8}$|-\d{4}$")


def credentials(variable):
    path = os.environ.get(variable)
    if not path:
        return None
    cred_path = os.path.expanduser(path)
    with open(cred_path) as file:
        text = file.read().strip()
    try:
        value = json.loads(text)
    except ValueError:
        value = None
    return value if isinstance(value, dict) else {"api_key": text}


def request(method, url, headers, body=None, timeout=120):
    data = None if body is None else json.dumps(body).encode()
    headers = {"Content-Type": "application/json", **headers}
    for attempt in range(5):
        req = urllib.request.Request(url, data=data, method=method, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=timeout) as response:
                return response.status, json.loads(response.read() or b"null")
        except urllib.error.HTTPError as error:
            raw = error.read()
            if error.code == 429 and attempt < 4:
                time.sleep(2 ** attempt)
                continue
            try:
                return error.code, json.loads(raw)
            except ValueError:
                return error.code, raw.decode(errors="replace")
        except (urllib.error.URLError, TimeoutError) as error:
            return 0, str(error)
    return 429, "throttled"


def title(model_id):
    """A name for a model whose list gives none: `gpt-4.1-mini` -> `GPT-4.1 Mini`."""
    words = model_id.split("-")
    if words[0] == "gpt" and len(words) > 1:
        words = [f"GPT-{words[1]}"] + words[2:]
    return " ".join(w if w[0].isdigit() or w.startswith("GPT") else w.capitalize() for w in words)


def say(provider, model, ok, why=""):
    print(f"  {'+' if ok else '-'} {model}" + (f"  ({why})" if why and not ok else ""), file=sys.stderr)


# ------------------------------------------------------------------ OpenAI


def openai(creds):
    auth = {"Authorization": f"Bearer {creds['api_key']}"}
    base = creds.get("base_url", "https://api.openai.com").rstrip("/").removesuffix("/v1")
    status, listed = request("GET", f"{base}/v1/models", auth)
    if status != 200:
        raise SystemExit(f"openai: listing models: HTTP {status}: {str(listed)[:300]}")
    candidates = sorted(
        m["id"] for m in listed["data"]
        if re.match(r"(gpt-|o\d|chat-latest)", m["id"]) and not NOT_CHAT.search(m["id"])
        and not DATED.search(m["id"])
    )
    models = []
    for model in candidates:
        token_field = "max_tokens" if model.startswith(("gpt-4", "gpt-3")) else "max_completion_tokens"
        status, answer = request("POST", f"{base}/v1/chat/completions", auth, {
            "model": model, "messages": [{"role": "user", "content": "Say ok."}], token_field: 16})
        ok = status == 200
        say("openai", model, ok, f"HTTP {status}")
        if ok:
            models.append({"provider": "OpenAI", "modelName": title(model), "modelId": model})
    return models


# --------------------------------------------------------------- Anthropic


def anthropic(creds):
    auth = {"x-api-key": creds["api_key"], "anthropic-version": "2023-06-01"}
    status, listed = request("GET", "https://api.anthropic.com/v1/models?limit=1000", auth)
    if status != 200:
        raise SystemExit(f"anthropic: listing models: HTTP {status}: {str(listed)[:300]}")
    names = {m["id"]: m.get("display_name") or title(m["id"]) for m in listed["data"]}
    # A dated id is listed under its alias too, where the alias answers.
    for model_id in list(names):
        alias = DATED.sub("", model_id)
        names.setdefault(alias, names[model_id])
    answered = []
    for model in sorted(names):
        status, answer = request("POST", "https://api.anthropic.com/v1/messages", auth, {
            "model": model, "max_tokens": 16, "messages": [{"role": "user", "content": "Say ok."}]})
        say("anthropic", model, status == 200, f"HTTP {status}")
        if status == 200:
            answered.append(model)
    # A dated id whose alias answers is listed as the alias alone.
    return [
        {"provider": "Anthropic", "modelName": names[model], "modelId": model}
        for model in answered
        if not (DATED.search(model) and DATED.sub("", model) in answered)
    ]


# ------------------------------------------------------------------ Gemini


def gemini(creds):
    auth = {"x-goog-api-key": creds["api_key"]}
    base = "https://generativelanguage.googleapis.com/v1beta"
    status, listed = request("GET", f"{base}/models?pageSize=1000", auth)
    if status != 200:
        raise SystemExit(f"gemini: listing models: HTTP {status}: {str(listed)[:300]}")
    candidates = sorted(
        (m["name"].removeprefix("models/"), m.get("displayName"), m)
        for m in listed["models"]
        if "generateContent" in m.get("supportedGenerationMethods", [])
        and not NOT_CHAT.search(m["name"]) and "preview" not in m["name"]
        and not DATED.search(m["name"])
    )
    models = []
    for model, name, _ in candidates:
        status, answer = request("POST", f"{base}/models/{model}:generateContent", auth, {
            "contents": [{"role": "user", "parts": [{"text": "Say ok."}]}]})
        ok = status == 200 and bool(answer.get("candidates"))
        say("gemini", model, ok, f"HTTP {status}")
        if ok:
            models.append({"provider": "Google", "modelName": name or title(model), "modelId": model})
    return models


# ----------------------------------------------------------------- Mistral


def mistral(creds):
    auth = {"Authorization": f"Bearer {creds['api_key']}"}
    status, listed = request("GET", "https://api.mistral.ai/v1/models", auth)
    if status != 200:
        raise SystemExit(f"mistral: listing models: HTTP {status}: {str(listed)[:300]}")
    candidates = sorted(
        m["id"] for m in listed["data"]
        if m.get("capabilities", {}).get("completion_chat") and not m.get("deprecation")
        and not NOT_CHAT.search(m["id"]) and (m["id"].endswith("-latest") or not re.search(r"-\d{4}$", m["id"]))
        and not m["id"].startswith(("zai-", "glm-", "deepseek-"))
    )
    # One id per model: Mistral lists each id with its aliases. The
    # `-latest` alias is kept where there is one, else the shortest id.
    aliases = {m["id"]: set(m.get("aliases") or []) | {m["id"]} for m in listed["data"]}
    kept = []
    for candidate in candidates:
        group = aliases.get(candidate, {candidate})
        if any(other in kept for other in group):
            continue
        named = sorted((g for g in group if g in candidates),
                       key=lambda g: (not g.endswith("-latest"), len(g), g))
        kept.append(named[0])
    candidates = sorted(kept)
    models = []
    for model in candidates:
        status, answer = request("POST", "https://api.mistral.ai/v1/chat/completions", auth, {
            "model": model, "messages": [{"role": "user", "content": "Say ok."}], "max_tokens": 16})
        ok = status == 200
        say("mistral", model, ok, f"HTTP {status}")
        if ok:
            models.append({"provider": "Mistral", "modelName": title(model.removesuffix("-latest")), "modelId": model})
    return models


# ----------------------------------------------------------------- Bedrock

TOOL = {"tools": [{"toolSpec": {"name": "lookup", "description": "Look up an order",
                                "inputSchema": {"json": {"type": "object", "properties": {
                                    "order": {"type": "string"}}, "required": ["order"]}}}}],
        "toolChoice": {"auto": {}}}
SCHEMA = {"textFormat": {"type": "json_schema", "structure": {"jsonSchema": {
    "name": "answer", "schema": json.dumps({"type": "object", "properties": {
        "ok": {"type": "boolean"}}, "required": ["ok"], "additionalProperties": False})}}}}
# What only this account lacks: the model is listed, unverified.
NOT_YET = re.compile(r"use case|access|not authorized|subscription|AccessDenied|verif", re.I)


def bedrock(creds):
    region = creds.get("region", "us-east-1")
    auth = {"Authorization": f"Bearer {creds['api_key']}"}
    control = f"https://bedrock.{region}.amazonaws.com"
    runtime = f"https://bedrock-runtime.{region}.amazonaws.com"
    status, listed = request("GET", f"{control}/foundation-models?byOutputModality=TEXT", auth)
    if status != 200:
        raise SystemExit(f"bedrock: listing models: HTTP {status}: {str(listed)[:300]}")
    foundation = {m["modelId"]: m for m in listed["modelSummaries"]
                  if m.get("modelLifecycle", {}).get("status") == "ACTIVE"
                  and not NOT_CHAT.search(m["modelId"])}
    status, profiles = request("GET", f"{control}/inference-profiles?typeEquals=SYSTEM_DEFINED&maxResults=1000", auth)
    profile_ids = [p["inferenceProfileId"] for p in profiles.get("inferenceProfileSummaries", [])] if status == 200 else []
    candidates = [m for m, s in foundation.items() if "ON_DEMAND" in s.get("inferenceTypesSupported", [])]
    candidates += [p for p in profile_ids if p.split(".", 1)[1] in foundation]
    models = []
    for model in sorted(set(candidates)):
        base_id = model.split(".", 1)[1] if model.split(".", 1)[0] in ("global", "us", "eu", "apac", "jp", "au", "ca") else model
        summary = foundation.get(base_id, {})

        def converse(extra):
            return request("POST", f"{runtime}/model/{model}/converse", auth, {
                "messages": [{"role": "user", "content": [{"text": "Say ok."}]}],
                "inferenceConfig": {"maxTokens": 32}, **extra})

        status, answer = converse({})
        message = answer.get("message", answer.get("Message", "")) if isinstance(answer, dict) else str(answer)
        verified = status == 200
        if not verified and not NOT_YET.search(message):
            say("bedrock", model, False, f"HTTP {status}: {message[:80]}")
            continue
        entry = {
            "provider": summary.get("providerName", base_id.split(".")[0]),
            "modelName": summary.get("modelName", title(base_id))
            + (f" ({model.split('.')[0]} inference profile)" if model != base_id else ""),
            "modelId": model,
            "lifecycleStatus": "ACTIVE",
            "inputModalities": summary.get("inputModalities", ["TEXT"]),
            "outputModalities": summary.get("outputModalities", ["TEXT"]),
            "supportsConverse": True,
            "supportsSystemPrompt": True,
        }
        if verified:
            entry["supportsToolUse"] = converse({"toolConfig": TOOL})[0] == 200
            entry["supportsStructuredOutput"] = converse({"outputConfig": SCHEMA})[0] == 200
        else:
            entry["verified"] = False
        say("bedrock", model, True)
        models.append(entry)
    return models


# -------------------------------------------------------------------- main

PROVIDERS = {
    "openai": ("AI_LIVE_OPENAI", openai, "OpenAI's GET /v1/models"),
    "anthropic": ("AI_LIVE_ANTHROPIC", anthropic, "Anthropic's GET /v1/models"),
    "gemini": ("AI_LIVE_GEMINI", gemini, "Gemini's GET /v1beta/models"),
    "mistral": ("AI_LIVE_MISTRAL", mistral, "Mistral's GET /v1/models"),
    "bedrock": ("AI_LIVE_BEDROCK_API_KEY", bedrock,
                "Bedrock's ListFoundationModels and ListInferenceProfiles"),
}


def main():
    wrote = 0
    for provider, (variable, fetch, listing) in PROVIDERS.items():
        creds = credentials(variable)
        if creds is None:
            print(f"SKIP {provider}: {variable} is not set", file=sys.stderr)
            continue
        print(f"=== {provider}", file=sys.stderr)
        models = fetch(creds)
        ids = {m["modelId"] for m in models}
        missing = [r for r in RECOMMENDED[provider] if r not in ids]
        if missing:
            raise SystemExit(f"{provider}: recommended models that did not answer: {missing}")
        for model in models:
            model["recommendedForAiAgent"] = model["modelId"] in RECOMMENDED[provider]
        models.sort(key=lambda m: (not m["recommendedForAiAgent"], m["modelId"]))
        catalog = {
            "generatedAt": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            "source": f"{listing}, each model asked a chat call as runtara makes it; "
                      "scripts/update-ai-model-catalogs.py",
            "models": models,
        }
        if provider == "bedrock":
            catalog["region"] = creds.get("region", "us-east-1")
        path = os.path.join(OUT, f"{provider}_models.generated.json")
        with open(path, "w") as out:
            json.dump(catalog, out, indent=2, ensure_ascii=False)
            out.write("\n")
        print(f"--- {provider}: {len(models)} models -> {os.path.relpath(path, ROOT)}", file=sys.stderr)
        wrote += 1
    return 0 if wrote else 1


if __name__ == "__main__":
    sys.exit(main())
