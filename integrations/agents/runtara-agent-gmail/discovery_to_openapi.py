#!/usr/bin/env python3
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Derives `openapi.yaml` from Google's Gmail API Discovery document.

Google publishes Gmail in its own Discovery format, not OpenAPI. This keeps
the methods the agent uses, as OpenAPI 3.0 that `scripts/connector_gen`
reads, and the schemas they reach:

- every path is the authenticated user's (`/gmail/v1/users/me/...`), so
  no step takes a `userId`;
- Google's global parameters (`alt`, `fields`, `key`, `quotaUser`, …) and
  the media-upload variants are left out: bodies are JSON;
- 64-bit ids, which Google writes as strings, stay strings, and base64url
  data (`format: byte`) is a string;
- a message part's own `parts` is any JSON, since a type that holds itself
  cannot be described as a step's output; `get-message-content` reads the
  tree instead;
- labels are created and changed with their writable fields only, and a
  draft is sent by its id.

Usage (Python 3.10+ with PyYAML, e.g. runtara's connector_gen venv):

    curl -sSL 'https://gmail.googleapis.com/$discovery/rest?version=v1' > discovery.json
    python discovery_to_openapi.py discovery.json > openapi.yaml

then put the new sha256 of `openapi.yaml` in `connector.yaml` and run
connector_gen's `fetch` and `generate`.
"""

import json
import sys

import yaml

# (resource path in the Discovery document, method, operationId, summary)
METHODS = [
    ("messages", "list", "listMessages", "List Messages"),
    ("messages", "get", "getMessage", "Get Message"),
    ("messages", "modify", "modifyMessage", "Modify Message Labels"),
    ("messages", "batchModify", "batchModifyMessages", "Modify Labels of Messages"),
    ("messages", "trash", "trashMessage", "Trash Message"),
    ("messages", "untrash", "untrashMessage", "Untrash Message"),
    ("messages.attachments", "get", "getAttachment", "Get Attachment"),
    ("threads", "list", "listThreads", "List Threads"),
    ("threads", "get", "getThread", "Get Thread"),
    ("threads", "modify", "modifyThread", "Modify Thread Labels"),
    ("threads", "trash", "trashThread", "Trash Thread"),
    ("threads", "untrash", "untrashThread", "Untrash Thread"),
    ("labels", "list", "listLabels", "List Labels"),
    ("labels", "get", "getLabel", "Get Label"),
    ("labels", "create", "createLabel", "Create Label"),
    ("labels", "patch", "updateLabel", "Update Label"),
    ("labels", "delete", "deleteLabel", "Delete Label"),
    ("drafts", "list", "listDrafts", "List Drafts"),
    ("drafts", "get", "getDraft", "Get Draft"),
    ("drafts", "send", "sendDraft", "Send Draft"),
    ("drafts", "delete", "deleteDraft", "Delete Draft"),
    ("history", "list", "listHistory", "List History"),
    ("", "getProfile", "getProfile", "Get Profile"),
]

# Request bodies written here instead of the Discovery schema, by operationId.
BODIES = {
    "createLabel": "LabelInput",
    "updateLabel": "LabelInput",
    "sendDraft": "DraftReference",
}

EXTRA_SCHEMAS = {
    "LabelInput": {
        "type": "object",
        "description": "A label's writable fields.",
        "properties": {
            "name": {"type": "string", "description": "The display name of the label."},
            "messageListVisibility": {
                "type": "string",
                "enum": ["show", "hide"],
                "description": "Whether messages with this label are shown in the message list.",
            },
            "labelListVisibility": {
                "type": "string",
                "enum": ["labelShow", "labelShowIfUnread", "labelHide"],
                "description": "Whether the label is shown in the label list.",
            },
            "color": {"$ref": "#/components/schemas/LabelColor"},
        },
    },
    "DraftReference": {
        "type": "object",
        "description": "The draft to send.",
        "required": ["id"],
        "properties": {
            "id": {"type": "string", "description": "The ID of the draft to send."},
        },
    },
}

# Required fields of the bodies written here, by operationId.
REQUIRED = {"createLabel": ["name"]}

SKIPPED_PARAMETERS = {"userId"}


def resource(discovery, path):
    node = discovery["resources"]["users"]
    for name in filter(None, path.split(".")):
        node = node["resources"][name]
    return node


def convert(schema, owner=None, name=None):
    """A Discovery schema as an OpenAPI 3.0 schema."""
    if "$ref" in schema:
        out = {"$ref": "#/components/schemas/" + schema["$ref"]}
        if "description" in schema:
            # 3.0 ignores siblings of $ref: wrap to keep the description.
            out = {"allOf": [out], "description": schema["description"]}
        return out
    out = {}
    kind = schema.get("type")
    fmt = schema.get("format")
    if kind == "string":
        out["type"] = "string"
        if fmt == "date-time":
            out["format"] = "date-time"
    elif kind == "integer":
        out["type"] = "integer"
        out["format"] = "int32" if fmt == "int32" else "int64"
    elif kind == "number":
        out["type"] = "number"
        out["format"] = "double"
    elif kind == "boolean":
        out["type"] = "boolean"
    elif kind == "array":
        out["type"] = "array"
        if (owner, name) == ("MessagePart", "parts"):
            out["items"] = {
                "type": "object",
                "additionalProperties": True,
                "description": "A child part, shaped as its parent: partId, mimeType, filename, headers, body and parts.",
            }
        else:
            out["items"] = convert(schema["items"])
    elif kind == "object":
        out["type"] = "object"
        if "properties" in schema:
            out["properties"] = {
                key: convert(value, owner, key)
                for key, value in sorted(schema["properties"].items())
            }
        if "additionalProperties" in schema:
            out["additionalProperties"] = convert(schema["additionalProperties"])
    elif kind == "any":
        pass
    else:
        raise SystemExit(f"unknown type {kind!r} in {owner}.{name}")
    if "enum" in schema:
        out["enum"] = schema["enum"]
    if "default" in schema and kind in ("string", "integer", "boolean"):
        value = schema["default"]
        if kind == "integer":
            value = int(value)
        elif kind == "boolean":
            value = value == "true"
        out["default"] = value
    description = schema.get("description")
    if description:
        out["description"] = description.strip()
    return out


def references(node, found):
    if isinstance(node, dict):
        ref = node.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/components/schemas/"):
            found.add(ref.rsplit("/", 1)[1])
        for value in node.values():
            references(value, found)
    elif isinstance(node, list):
        for value in node:
            references(value, found)


def main():
    with open(sys.argv[1]) as f:
        discovery = json.load(f)
    paths = {}
    for res, method_name, operation_id, summary in METHODS:
        method = resource(discovery, res)["methods"][method_name]
        path = "/" + method["path"].replace("{userId}", "me")
        parameters = []
        ordered = method.get("parameterOrder", [])
        names = ordered + sorted(n for n in method.get("parameters", {}) if n not in ordered)
        for pname in names:
            if pname in SKIPPED_PARAMETERS:
                continue
            p = method["parameters"][pname]
            schema = convert({k: v for k, v in p.items() if k not in ("location", "repeated", "required", "description")})
            if p.get("repeated"):
                schema = {"type": "array", "items": schema}
            parameter = {
                "name": pname,
                "in": p["location"],
                "description": p.get("description", "").strip(),
                "schema": schema,
            }
            if p.get("required") or p["location"] == "path":
                parameter["required"] = True
            if p.get("repeated") and p["location"] == "query":
                parameter["style"] = "form"
                parameter["explode"] = True
            parameters.append(parameter)
        operation = {
            "operationId": operation_id,
            "summary": summary,
            "description": method.get("description", "").strip(),
            "tags": [res.split(".")[0] or "users"],
        }
        if parameters:
            operation["parameters"] = parameters
        body = BODIES.get(operation_id) or (method.get("request") or {}).get("$ref")
        if body:
            operation["requestBody"] = {
                "required": True,
                "content": {"application/json": {"schema": {"$ref": "#/components/schemas/" + body}}},
            }
        if "response" in method:
            operation["responses"] = {
                "200": {
                    "description": "Successful response",
                    "content": {
                        "application/json": {
                            "schema": {"$ref": "#/components/schemas/" + method["response"]["$ref"]}
                        }
                    },
                }
            }
        else:
            operation["responses"] = {"204": {"description": "Successful response"}}
        paths.setdefault(path, {})[method["httpMethod"].lower()] = operation

    # The schemas the operations reach.
    schemas = {}
    pending = set()
    references(paths, pending)
    while pending:
        name = pending.pop()
        if name in schemas:
            continue
        if name in EXTRA_SCHEMAS:
            schema = json.loads(json.dumps(EXTRA_SCHEMAS[name]))
        else:
            source = discovery["schemas"][name]
            schema = convert(source, name)
        for op_id, fields in REQUIRED.items():
            if BODIES.get(op_id) == name:
                schema["required"] = fields
        schemas[name] = schema
        found = set()
        references(schema, found)
        pending |= found - set(schemas)

    document = {
        "openapi": "3.0.3",
        "info": {
            "title": "Gmail API",
            "version": "v1",
            "description": (
                f"Derived by discovery_to_openapi.py from Google's Gmail API Discovery document, "
                f"revision {discovery['revision']}: the methods runtara-agent-gmail uses."
            ),
        },
        "servers": [{"url": "https://gmail.googleapis.com"}],
        "paths": {path: paths[path] for path in sorted(paths)},
        "components": {"schemas": {name: schemas[name] for name in sorted(schemas)}},
    }
    yaml.safe_dump(document, sys.stdout, sort_keys=False, allow_unicode=True, width=100)


if __name__ == "__main__":
    main()
