#!/usr/bin/env python3
# Copyright (C) 2026 SyncMyOrders Sp. z o.o.
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Derives `openapi.yaml` from Google's Sheets API v4 Discovery document.

Google publishes Sheets in its own Discovery format, not OpenAPI. This keeps
the methods the agent generates, as OpenAPI 3.0 that `scripts/connector_gen`
reads:

- only the schemas in TYPED stay typed; a reference to any other (cell
  formats, charts, the 74 kinds of a batch update's request, a whole
  spreadsheet) is any JSON, so the agent's description stays small and a
  workflow still passes such objects through as Google documents them;
- Google's global parameters (`alt`, `fields`, `key`, …) are left out;
- 64-bit numbers, which Google writes as strings, stay strings.

Usage (Python 3.10+ with PyYAML, e.g. runtara's connector_gen venv):

    curl -sSL 'https://sheets.googleapis.com/$discovery/rest?version=v4' > discovery.json
    python discovery_to_openapi.py discovery.json > openapi.yaml

then put the new sha256 of `openapi.yaml` in `connector.yaml` and run
connector_gen's `fetch` and `generate`.
"""

import json
import sys

import yaml

# (resource path in the Discovery document, method, operationId, summary)
METHODS = [
    ("spreadsheets.values", "get", "getValues", "Get Values"),
    ("spreadsheets.values", "batchGet", "batchGetValues", "Get Values of Ranges"),
    ("spreadsheets.values", "update", "updateValues", "Update Values"),
    ("spreadsheets.values", "batchUpdate", "batchUpdateValues", "Update Values of Ranges"),
    ("spreadsheets.values", "append", "appendValues", "Append Values"),
    ("spreadsheets.values", "clear", "clearValues", "Clear Values"),
    ("spreadsheets.values", "batchClear", "batchClearValues", "Clear Values of Ranges"),
    ("spreadsheets", "batchUpdate", "batchUpdateSpreadsheet", "Batch Update Spreadsheet"),
    ("spreadsheets.sheets", "copyTo", "copySheetTo", "Copy Sheet to Spreadsheet"),
]

# The schemas kept typed; any other is any JSON.
TYPED = {
    "ValueRange",
    "BatchGetValuesResponse",
    "UpdateValuesResponse",
    "AppendValuesResponse",
    "ClearValuesRequest",
    "ClearValuesResponse",
    "BatchClearValuesRequest",
    "BatchClearValuesResponse",
    "BatchUpdateValuesRequest",
    "BatchUpdateValuesResponse",
    "BatchUpdateSpreadsheetRequest",
    "BatchUpdateSpreadsheetResponse",
    "CopySheetToAnotherSpreadsheetRequest",
    "SheetProperties",
    "GridProperties",
}


def resource(discovery, path):
    node = discovery
    for name in path.split("."):
        node = node["resources"][name]
    return node


def opaque(name, description=None):
    out = {"type": "object", "additionalProperties": True}
    text = description or f"A {name}, as Google's Sheets API documents it."
    out["description"] = text.strip()
    return out


def convert(schema, owner=None, name=None):
    """A Discovery schema as an OpenAPI 3.0 schema."""
    if "$ref" in schema:
        ref = schema["$ref"]
        if ref not in TYPED:
            return opaque(ref, schema.get("description"))
        out = {"$ref": "#/components/schemas/" + ref}
        if "description" in schema:
            out = {"allOf": [out], "description": schema["description"].strip()}
        return out
    out = {}
    kind = schema.get("type")
    fmt = schema.get("format")
    if kind == "string":
        out["type"] = "string"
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
        out["items"] = convert(schema["items"], owner, name)
    elif kind == "object":
        out["type"] = "object"
        if "properties" in schema:
            out["properties"] = {
                key: convert(value, owner, key)
                for key, value in sorted(schema["properties"].items())
            }
        if "additionalProperties" in schema:
            out["additionalProperties"] = convert(schema["additionalProperties"], owner, name)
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
        path = "/" + method["path"]
        parameters = []
        ordered = method.get("parameterOrder", [])
        names = ordered + sorted(n for n in method.get("parameters", {}) if n not in ordered)
        for pname in names:
            p = method["parameters"][pname]
            schema = convert({k: v for k, v in p.items()
                              if k not in ("location", "repeated", "required", "description")})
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
            "tags": [res.split(".")[-1]],
            "parameters": parameters,
        }
        body = (method.get("request") or {}).get("$ref")
        if body:
            operation["requestBody"] = {
                "required": True,
                "content": {"application/json": {"schema": {"$ref": "#/components/schemas/" + body}}},
            }
        response = method["response"]["$ref"]
        operation["responses"] = {
            "200": {
                "description": "Successful response",
                "content": {"application/json": {"schema": {"$ref": "#/components/schemas/" + response}}},
            }
        }
        paths.setdefault(path, {})[method["httpMethod"].lower()] = operation

    schemas = {}
    pending = set()
    references(paths, pending)
    while pending:
        name = pending.pop()
        if name in schemas:
            continue
        if name not in TYPED:
            raise SystemExit(f"{name} is referred to directly but not in TYPED")
        schema = convert(discovery["schemas"][name], name)
        schemas[name] = schema
        found = set()
        references(schema, found)
        pending |= found - set(schemas)

    document = {
        "openapi": "3.0.3",
        "info": {
            "title": "Google Sheets API",
            "version": "v4",
            "description": (
                f"Derived by discovery_to_openapi.py from Google's Sheets API Discovery document, "
                f"revision {discovery['revision']}: the methods runtara-agent-google-sheets generates."
            ),
        },
        "servers": [{"url": "https://sheets.googleapis.com"}],
        "paths": {path: paths[path] for path in sorted(paths)},
        "components": {"schemas": {name: schemas[name] for name in sorted(schemas)}},
    }
    yaml.safe_dump(document, sys.stdout, sort_keys=False, allow_unicode=True, width=100)


if __name__ == "__main__":
    main()
