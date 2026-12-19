#!/usr/bin/env python3
"""Tests for connector_gen.py.

The render tests need openapi-generator-cli (see README.md) and the
repository's rustfmt; they are skipped when the generator is not installed.

    python scripts/connector_gen/test_connector_gen.py
"""

import contextlib
import hashlib
import copy
import io
import json
import re
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import connector_gen as cg  # noqa: E402

TESTDATA = Path(__file__).resolve().parent / "testdata"
OPERATIONS = ["listItems", "updateItem", "deleteItem", "countTags", "countItems"]


def sample_spec() -> dict:
    return cg.load_spec((TESTDATA / "sample-spec.yaml").read_bytes())


def generator_available() -> bool:
    try:
        cg.generator_cli()
        return True
    except SystemExit:
        return False


def write_crate(crate: Path, spec: dict, operations: list, integration_id="sample_token", agent=None,
                **config) -> dict:
    (crate / "connector.yaml").write_text(yaml.safe_dump({
        "agent": {
            "id": "sample",
            "name": "Sample & Co",
            "description": 'Sample "agent".',
            "integration_id": integration_id,
            "error_prefix": "SAMPLE",
            **(agent or {}),
        },
        "spec": {"url": "unused", "sha256": "unused"},
        "operations": operations,
        **config,
    }))
    sliced = cg.slice_spec(spec, operations, config.get("model_names"), config.get("body_envelopes") or [],
                           input_names=config.get("input_names") or {})
    cg.describe_fields(sliced, config.get("labels") or {})
    cg.write_json(crate / "spec.slice.json", sliced)
    return sliced


def operation(sliced: dict, operation_id: str) -> dict:
    return next(
        op for item in sliced["paths"].values() for method, op in item.items()
        if method in cg.HTTP_METHODS and op["operationId"] == operation_id
    )


class LoadSpecTest(unittest.TestCase):
    def test_yaml_1_1_quirks_are_read_as_openapi_means_them(self):
        spec = cg.load_spec(
            b"responses:\n  200: {description: ok}\n  default: {description: err}\n"
            b"example: 2024-01-31\nenum: [yes, no, on, off]\nflag: true\n"
        )
        self.assertEqual(sorted(spec["responses"]), ["200", "default"])
        self.assertEqual(spec["example"], "2024-01-31")
        self.assertEqual(spec["enum"], ["yes", "no", "on", "off"])
        self.assertIs(spec["flag"], True)

    def test_bare_equals_sign_is_a_string(self):
        self.assertEqual(cg.load_spec(b"example:\n  - change: =\n"), {"example": [{"change": "="}]})

    def test_tabs_after_a_value_are_whitespace(self):
        # UPS's Tracking spec: `default: <tab><tab>` on a CRLF line.
        spec = cg.load_spec(b"a:\r\n  default: \t\t  \r\n  b: x\t\r\n  c: \"keep\tinside\"\r\n")
        self.assertEqual(spec, {"a": {"default": None, "b": "x", "c": "keep\tinside"}})


class HumanizeTest(unittest.TestCase):
    def test_splits_words_and_keeps_acronyms(self):
        self.assertEqual(cg.humanize("person_id"), "Person ID")
        self.assertEqual(cg.humanize("personId"), "Person ID")
        self.assertEqual(cg.humanize("x-api-token"), "X API Token")
        self.assertEqual(cg.humanize("HTMLBody"), "HTML Body")
        self.assertEqual(cg.humanize("label_ids"), "Label IDs")
        self.assertEqual(cg.humanize("page[size]"), "Page Size")


class SliceTest(unittest.TestCase):
    def test_keeps_listed_operations_and_their_components(self):
        sliced = cg.slice_spec(sample_spec(), ["countItems"])
        self.assertEqual(list(sliced["paths"]), ["/count"])
        self.assertNotIn("schemas", sliced["components"])

        sliced = cg.slice_spec(sample_spec(), ["listItems"])
        # SortOrder is inlined and Legacy only reached through an inlined $ref.
        self.assertEqual(list(sliced["components"]["schemas"]), ["Item"])

    def test_marks_side_effects_first_operation_and_summary(self):
        sliced = cg.slice_spec(sample_spec(), ["updateItem", "listItems", "deleteItem"])
        update = operation(sliced, "updateItem")
        self.assertTrue(update["x-runtara-side-effects"])
        self.assertTrue(update["x-runtara-first"])
        self.assertNotIn("x-runtara-side-effects", operation(sliced, "listItems"))
        self.assertEqual(operation(sliced, "deleteItem")["x-runtara-summary"], "Delete Item")

    def test_one_tag_per_operation(self):
        sliced = cg.slice_spec(sample_spec(), ["listItems"])
        self.assertEqual(operation(sliced, "listItems")["tags"], ["items"])

    def test_optional_cookie_parameter_is_dropped(self):
        sliced = cg.slice_spec(sample_spec(), ["listItems"])
        names = [p["name"] for p in operation(sliced, "listItems")["parameters"]]
        self.assertNotIn("session", names)

    def test_enum_and_internal_refs_are_inlined(self):
        sliced = cg.slice_spec(sample_spec(), ["listItems"])
        order = next(p for p in operation(sliced, "listItems")["parameters"] if p["name"] == "order")
        self.assertEqual(order["schema"], {"type": "string", "enum": ["asc", "desc"]})
        legacy = sliced["components"]["schemas"]["Item"]["properties"]["legacy_state"]
        self.assertEqual(legacy, {"type": "string", "enum": ["a", "b"]})

    def test_plain_integers_widen_to_int64(self):
        sliced = cg.slice_spec(sample_spec(), ["countItems"])
        schema = operation(sliced, "countItems")["responses"]["200"]["content"]["application/json"]["schema"]
        self.assertEqual(schema, {"type": "integer", "format": "int64"})

    def test_unknown_operation_fails(self):
        with self.assertRaises(SystemExit):
            cg.slice_spec(sample_spec(), ["noSuchOperation"])


def spec_with(op: dict, schemas: dict = None, method: str = "post", **components) -> dict:
    op = {"operationId": "op", "responses": {"204": {"description": "ok"}}, **op}
    return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"},
            "paths": {"/x": {method: op}}, "components": {"schemas": schemas or {}, **components}}


def json_body(schema: dict) -> dict:
    return {"requestBody": {"content": {"application/json": {"schema": schema}}}}


def ok_json(schema: dict, **media) -> dict:
    return {"responses": {"200": {"description": "ok", "content": {"application/json": {
        "schema": schema, **media}}}}}


class OwnServersTest(unittest.TestCase):
    """A path or operation naming its own server, as Exa's Websets do."""

    @staticmethod
    def spec(servers, at="path", top=("https://api.example.com",)) -> dict:
        op = {"operationId": "op", "responses": {"204": {"description": "ok"}}}
        item = {"get": op}
        (item if at == "path" else op)["servers"] = [{"url": url} for url in servers]
        spec = {"openapi": "3.1.0", "info": {"title": "t", "version": "1"},
                "paths": {"/v0/sets/{id}": item}, "components": {}}
        if top:
            spec["servers"] = [{"url": url} for url in top]
        return spec

    def test_its_path_goes_before_the_operations(self):
        for at in ("path", "operation"):
            with self.subTest(at):
                sliced = cg.slice_spec(self.spec(["https://api.example.com/websets/"], at), ["op"])
                self.assertEqual(list(sliced["paths"]), ["/websets/v0/sets/{id}"])
                self.assertNotIn("servers", sliced["paths"]["/websets/v0/sets/{id}"]["get"])

    def test_relative_to_the_specs_own_path(self):
        sliced = cg.slice_spec(self.spec(["https://api.example.com/api/sets"],
                                         top=("https://api.example.com/api",)), ["op"])
        self.assertEqual(list(sliced["paths"]), ["/sets/v0/sets/{id}"])

    def test_the_operations_server_wins_over_its_paths(self):
        spec = self.spec(["https://api.example.com/one"])
        spec["paths"]["/v0/sets/{id}"]["get"]["servers"] = [{"url": "https://api.example.com/two"}]
        self.assertEqual(list(cg.slice_spec(spec, ["op"])["paths"]), ["/two/v0/sets/{id}"])

    def test_refusals(self):
        for servers, top, message in (
            (["https://other.example.com/sets"], ("https://api.example.com",), "another host"),
            (["https://api.example.com/v2"], ("https://api.example.com/v1",), "outside the spec's"),
        ):
            with self.subTest(servers), self.assertRaises(SystemExit) as raised:
                cg.slice_spec(self.spec(servers, top=top), ["op"])
            self.assertIn(message, str(raised.exception))


class OmitFieldsTest(unittest.TestCase):
    SCHEMAS = {"SearchRequest": {"type": "object", "required": ["query"], "properties": {
        "query": {"type": "string"}, "stream": {"type": "boolean"}, "livecrawl": {"type": "string"}}}}

    def spec(self) -> dict:
        spec = spec_with({**json_body({"$ref": "#/components/schemas/SearchRequest"}),
                          **ok_json({"$ref": "#/components/schemas/SearchRequest"})}, copy.deepcopy(self.SCHEMAS))
        return spec

    def test_fields_are_left_out_of_the_body_only(self):
        sliced = cg.slice_spec(self.spec(), ["op"], omit_fields=["stream", "livecrawl"])
        body = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(list(body["properties"]), ["query"])
        self.assertEqual(body["required"], ["query"])
        # The response shares the component, which keeps every field.
        self.assertEqual(sorted(sliced["components"]["schemas"]["SearchRequest"]["properties"]),
                         ["livecrawl", "query", "stream"])

    def test_refusals(self):
        for names, message in ((["query"], "required"), (["nothing"], "omit_fields")):
            with self.subTest(names), self.assertRaises(SystemExit) as raised:
                cg.slice_spec(self.spec(), ["op"], omit_fields=names)
            self.assertIn(message, str(raised.exception))


class NormalizeTest(unittest.TestCase):
    """Spec shapes the templates could not render as written are rewritten by `fetch`."""

    def test_example_refs_are_inlined(self):
        spec = spec_with(
            ok_json({"type": "object"}, examples={"one": {"$ref": "#/components/examples/One"}}),
            examples={"One": {"value": {"id": 1}}},
        )
        sliced = cg.slice_spec(spec, ["op"])
        self.assertEqual(cg.response_examples(sliced), {"op": {"id": 1}})
        self.assertNotIn("examples", sliced["components"])

    def test_of_several_examples_the_first_by_name_is_the_fixture(self):
        # The slice is saved with sorted keys, so `check` reads the examples in
        # another order than `fetch` did.
        spec = spec_with(ok_json({"type": "object"}, examples={
            "b, written first": {"value": {"id": 2}}, "a": {"value": {"id": 1}}}))
        sliced = cg.slice_spec(spec, ["op"])
        saved = json.loads(json.dumps(sliced, sort_keys=True))
        self.assertEqual(cg.response_examples(sliced), {"op": {"id": 1}})
        self.assertEqual(cg.response_examples(saved), {"op": {"id": 1}})

    def test_example_given_as_a_json_string_is_decoded(self):
        sliced = cg.slice_spec(spec_with(ok_json({"type": "object"}, example='{"id": 1}')), ["op"])
        self.assertEqual(cg.response_examples(sliced), {"op": {"id": 1}})

    def test_plain_string_examples_stay_strings(self):
        for example in ("done", "12", "{not json"):
            sliced = cg.slice_spec(spec_with(ok_json({"type": "string"}, example=example)), ["op"])
            self.assertEqual(cg.response_examples(sliced), {"op": example})

    def test_deep_object_query_parameter_is_one_parameter_per_field(self):
        page = {"in": "query", "name": "page", "style": "deepObject", "description": "Pagination", "schema": {
            "oneOf": [
                {"type": "integer"},
                {"type": "object", "properties": {
                    "size": {"type": "integer", "description": "Page size"},
                    "after": {"type": "string"},
                }},
            ]}}
        sliced = cg.slice_spec(spec_with({"parameters": [page]}, method="get"), ["op"])
        params = operation(sliced, "op")["parameters"]
        # The page-number alternative stays an input under the parameter's own name.
        self.assertEqual([p["name"] for p in params], ["page", "page[size]", "page[after]"])
        self.assertEqual(params[0]["schema"], {"type": "integer", "format": "int64"})
        self.assertEqual(params[0]["description"], "Pagination")
        self.assertEqual(params[1]["description"], "Page size")
        self.assertEqual(params[2]["description"], "Pagination")
        self.assertEqual(params[1]["schema"], {"type": "integer", "format": "int64"})

    def test_required_scalar_or_object_parameter_requires_neither_form(self):
        page = {"in": "query", "name": "page", "required": True, "style": "deepObject", "schema": {"oneOf": [
            {"type": "integer"},
            {"type": "object", "required": ["size"], "properties": {"size": {"type": "integer"}}},
        ]}}
        flt = {"in": "query", "name": "filter", "required": True, "style": "deepObject", "schema": {
            "type": "object", "required": ["status"], "properties": {"status": {"type": "string"}}}}
        sliced = cg.slice_spec(spec_with({"parameters": [page, flt]}, method="get"), ["op"])
        required = {p["name"]: p.get("required", False) for p in operation(sliced, "op")["parameters"]}
        # `{"page": 3}` alone is valid, so `page[size]` cannot be required...
        self.assertEqual(required["page"], False)
        self.assertEqual(required["page[size]"], False)
        # ...while an object-only parameter keeps its required fields.
        self.assertEqual(required["filter[status]"], True)

    def test_form_object_query_parameter_sends_its_fields_unprefixed(self):
        # No `style` means `form` with `explode: true`: status=…&owner=…, not filter[status]=….
        flt = {"in": "query", "name": "filter", "schema": {"type": "object", "properties": {
            "status": {"type": "string"}, "owner": {"type": "string"}}}}
        sliced = cg.slice_spec(spec_with({"parameters": [flt]}, method="get"), ["op"])
        self.assertEqual([p["name"] for p in operation(sliced, "op")["parameters"]], ["status", "owner"])

    def test_array_query_parameter_of_undeclared_objects_is_sent_as_strings(self):
        # Jira's `properties` on project search: items are a `StringList` with no fields.
        names = {"in": "query", "name": "properties", "description": "Property names",
                 "schema": {"type": "array", "items": {"$ref": "#/components/schemas/StringList"}}}
        spec = spec_with({"parameters": [names]}, method="get",
                         schemas={"StringList": {"type": "object", "additionalProperties": False}})
        with contextlib.redirect_stdout(io.StringIO()) as out:
            sliced = cg.slice_spec(spec, ["op"])
        param = operation(sliced, "op")["parameters"][0]
        self.assertEqual(param["schema"], {"type": "array", "items": {"type": "string"}})
        self.assertEqual(param["description"], "Property names")
        self.assertNotIn("StringList", sliced["components"].get("schemas", {}))
        self.assertIn("`properties`", out.getvalue())

    def test_shared_request_body_is_unwrapped_once_per_operation(self):
        user = {"type": "object", "properties": {
            "name": {"type": "string"},
            "organization": {"type": "object", "properties": {"name": {"type": "string"}}},
        }}
        body = {"$ref": "#/components/requestBodies/UserBody"}
        spec = {"openapi": "3.0.1", "info": {"title": "t", "version": "1"},
                "paths": {"/users": {"post": {"operationId": "createUser", "requestBody": body,
                                              "responses": {"204": {"description": "ok"}}}},
                          "/users/{id}": {"put": {"operationId": "updateUser", "requestBody": dict(body),
                                                  "parameters": [{"in": "path", "name": "id", "required": True,
                                                                  "schema": {"type": "string"}}],
                                                  "responses": {"204": {"description": "ok"}}}},
                          "/organizations": {"post": {"operationId": "createOrganization",
                                                      "responses": {"204": {"description": "ok"}},
                                                      **json_body({"type": "object", "properties": {
                                                          "organization": user["properties"]["organization"]}})}}},
                "components": {"requestBodies": {"UserBody": {"content": {"application/json": {
                    "schema": {"type": "object", "properties": {"user": user}}}}}}}}
        sliced = cg.slice_spec(spec, ["createUser", "updateUser", "createOrganization"],
                               body_envelopes=["user", "organization"])
        for op_id in ("createUser", "updateUser"):
            body = operation(sliced, op_id)["requestBody"]
            self.assertEqual(body["x-runtara-body-envelope"], "user", op_id)
            fields = body["content"]["application/json"]["schema"]["properties"]
            self.assertEqual(list(fields), ["name", "organization"], op_id)

    def test_envelope_beside_a_required_field_fails(self):
        body = json_body({"type": "object", "required": ["ticket", "via_id"], "properties": {
            "ticket": {"type": "object", "properties": {"subject": {"type": "string"}}},
            "via_id": {"type": "integer"},
        }})
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec_with(body), ["op"], body_envelopes=["ticket"])
        self.assertIn("via_id", str(raised.exception))

    def test_scalar_alternatives_of_a_parameter_are_sent_as_text(self):
        brand = {"in": "query", "name": "brand", "schema": {"oneOf": [{"type": "string"}, {"type": "integer"}]}}
        sliced = cg.slice_spec(spec_with({"parameters": [brand]}, method="get"), ["op"])
        self.assertEqual(operation(sliced, "op")["parameters"][0]["schema"], {"type": "string"})

    def test_open_object_with_fields_keeps_its_model(self):
        schema = {"type": "object", "additionalProperties": True, "properties": {"id": {"type": "string"}}}
        sliced = cg.slice_spec(spec_with(ok_json(schema)), ["op"])
        kept = operation(sliced, "op")["responses"]["200"]["content"]["application/json"]["schema"]
        self.assertNotIn("additionalProperties", kept)

    # Exa's spelling of "any value": null, boolean, number, string, array of
    # itself, or an object of itself.
    JSON_VALUE = {"description": "Any JSON value.", "oneOf": [
        {"type": "null"}, {"type": "boolean"}, {"type": "number"}, {"type": "string"},
        {"type": "array", "items": {"$ref": "#/components/schemas/JsonValue"}},
        {"type": "object", "propertyNames": {"type": "string"},
         "additionalProperties": {"$ref": "#/components/schemas/JsonValue"}},
    ]}

    def test_open_object_of_any_value_with_fields_keeps_its_model(self):
        schemas = {
            "JsonValue": self.JSON_VALUE,
            "RunError": {"type": "object", "properties": {"code": {"type": "string"}},
                         "additionalProperties": {"$ref": "#/components/schemas/JsonValue"}},
        }
        sliced = cg.slice_spec(spec_with(ok_json({"$ref": "#/components/schemas/RunError"}), schemas), ["op"])
        self.assertNotIn("additionalProperties", sliced["components"]["schemas"]["RunError"])
        # Nothing refers to it any more.
        self.assertNotIn("JsonValue", sliced["components"]["schemas"])

    def test_open_object_of_some_values_keeps_them(self):
        schemas = {
            "Scalar": {"oneOf": [{"type": "boolean"}, {"type": "number"}, {"type": "string"}]},
            "Tagged": {"type": "object", "properties": {"id": {"type": "string"}},
                       "additionalProperties": {"$ref": "#/components/schemas/Scalar"}},
        }
        sliced = cg.slice_spec(spec_with(ok_json({"$ref": "#/components/schemas/Tagged"}), schemas), ["op"])
        self.assertEqual(sliced["components"]["schemas"]["Tagged"]["additionalProperties"],
                         {"$ref": "#/components/schemas/Scalar"})

    def test_accepts_any(self):
        spec = {"components": {"schemas": {"JsonValue": self.JSON_VALUE}}}
        for schema, expected in (
            (True, True), ({}, True), ({"description": "anything"}, True),
            ({"$ref": "#/components/schemas/JsonValue"}, True),
            ({"anyOf": [{"type": "boolean"}, {"type": "integer"}, {"type": "string"},
                        {"type": "array"}, {"type": "object"}]}, True),
            ({"type": "string"}, False), (False, False),
            ({"oneOf": [{"type": "boolean"}, {"type": "number"}, {"type": "string"}, {"type": "array"},
                        {"type": "object", "properties": {"id": {"type": "string"}}}]}, False),
        ):
            with self.subTest(schema):
                self.assertEqual(cg.accepts_any(spec, schema), expected)

    def test_schema_names_match_the_generated_struct(self):
        schemas = {
            "EmailCCObject": {"type": "object", "properties": {"user": {"$ref": "#/components/schemas/UserObject"}}},
            "UserObject": {"type": "object", "properties": {"id": {"type": "string"}}},
        }
        spec = spec_with(ok_json({"$ref": "#/components/schemas/EmailCCObject"}), schemas)
        sliced = cg.slice_spec(spec, ["op"])
        self.assertEqual(sorted(sliced["components"]["schemas"]), ["EmailCcObject", "UserObject"])
        response = operation(sliced, "op")["responses"]["200"]["content"]["application/json"]
        self.assertEqual(response["schema"], {"$ref": "#/components/schemas/EmailCcObject"})
        # A `model_names` entry wins, and every use of the schema follows it.
        sliced = cg.slice_spec(spec_with(ok_json({"$ref": "#/components/schemas/EmailCCObject"}), schemas),
                               ["op"], {"EmailCCObject": "EmailCopy"})
        self.assertEqual(sorted(sliced["components"]["schemas"]), ["EmailCopy", "UserObject"])
        response = operation(sliced, "op")["responses"]["200"]["content"]["application/json"]
        self.assertEqual(response["schema"], {"$ref": "#/components/schemas/EmailCopy"})
        # A rename onto a schema the spec already has is refused.
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec_with(ok_json({"$ref": "#/components/schemas/EmailCCObject"}), schemas),
                          ["op"], {"EmailCCObject": "UserObject"})
        self.assertIn("model_names", str(raised.exception))

    def test_body_envelope_becomes_the_body(self):
        ticket = {"type": "object", "properties": {"subject": {"type": "string"}}}
        body = json_body({"type": "object", "required": ["ticket"], "properties": {
            "ticket": {"$ref": "#/components/schemas/Ticket"},
            "system_metadata": {"type": "object"},
        }})
        sliced = cg.slice_spec(spec_with(body, {"Ticket": ticket}), ["op"], body_envelopes=["ticket"])
        body = operation(sliced, "op")["requestBody"]
        self.assertEqual(body["x-runtara-body-envelope"], "ticket")
        self.assertEqual(body["content"]["application/json"]["schema"], {"$ref": "#/components/schemas/Ticket"})

    def test_envelope_of_several_shapes_offers_all_their_fields(self):
        body = json_body({"type": "object", "properties": {"user": {"anyOf": [
            {"type": "object", "properties": {"name": {"type": "string"}, "email": {"type": "string"}}},
            {"type": "object", "properties": {"email": {"type": "string"}, "password": {"type": "string"}}},
        ]}}})
        sliced = cg.slice_spec(spec_with(body), ["op"], body_envelopes=["user"])
        body = operation(sliced, "op")["requestBody"]
        self.assertEqual(body["x-runtara-body-envelope"], "user")
        schema = body["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["name", "email", "password"])
        self.assertNotIn("required", schema)

    def test_envelope_without_fields_stays_one_input(self):
        body = json_body({"type": "object", "properties": {"user": {"oneOf": [{"type": "object"}]}}})
        sliced = cg.slice_spec(spec_with(body), ["op"], body_envelopes=["user"])
        self.assertNotIn("x-runtara-body-envelope", operation(sliced, "op")["requestBody"])

    def test_all_of_body_merges_its_parts(self):
        # Shippo's `ShipmentCreateRequest`: a shared base and the fields of creation.
        base = {"type": "object", "required": ["currency"], "properties": {
            "currency": {"type": "string"}, "note": {"type": "string", "description": "Base"}}}
        named = {"allOf": [{"$ref": "#/components/schemas/Base"}]}
        body = json_body({"allOf": [
            {"$ref": "#/components/schemas/Named"},
            {"required": ["to"], "properties": {"to": {"type": "string"}, "note": {"description": "Refined"}}},
        ]})
        sliced = cg.slice_spec(spec_with(body, {"Base": base, "Named": named}), ["op"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(schema["type"], "object")
        self.assertEqual(list(schema["properties"]), ["currency", "note", "to"])
        self.assertEqual(schema["required"], ["currency", "to"])
        # The later part refines the base: the description changes, the type stays.
        self.assertEqual(schema["properties"]["note"], {"type": "string", "description": "Refined"})
        self.assertNotIn("allOf", schema)

    def test_one_of_body_offers_the_fields_of_every_shape(self):
        # Shippo's transaction: from a rate, or instant from a shipment.
        base = {"type": "object", "properties": {"label": {"type": "string"}}}
        instant = {"allOf": [{"$ref": "#/components/schemas/Base"}], "required": ["shipment"], "properties": {
            "shipment": {"type": "string"}}}
        rated = {"type": "object", "required": ["rate"], "properties": {
            "rate": {"type": "string"}, "label": {"type": "string"}}}
        body = json_body({"oneOf": [{"$ref": "#/components/schemas/Rated"}, {"$ref": "#/components/schemas/Instant"}]})
        sliced = cg.slice_spec(spec_with(body, {"Base": base, "Instant": instant, "Rated": rated}), ["op"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["rate", "label", "shipment"])
        self.assertNotIn("required", schema)
        self.assertNotIn("oneOf", schema)

    def test_one_of_body_keeps_what_every_shape_requires(self):
        body = json_body({"oneOf": [
            {"type": "object", "required": ["a", "b"], "properties": {"a": {"type": "string"}, "b": {"type": "string"}}},
            {"type": "object", "required": ["a", "c"], "properties": {"a": {"type": "string"}, "c": {"type": "string"}}},
        ]})
        sliced = cg.slice_spec(spec_with(body), ["op"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(schema["required"], ["a"])

    def test_shapes_beside_fields_add_their_own(self):
        email = {"required": ["email"], "properties": {"email": {"type": "string"}}}
        phone = {"required": ["phone"], "properties": {"phone": {"type": "string"}}}
        common = {"type": "object", "required": ["name"], "properties": {"name": {"type": "string"}}}
        for label, schema in (
            ("beside the fields", {**common, "oneOf": [email, phone]}),
            ("any of", {**common, "anyOf": [email, phone]}),
            ("one of and any of", {**common, "oneOf": [email], "anyOf": [phone]}),
            ("in an all of part", {"allOf": [{**common, "oneOf": [email, phone]}]}),
            ("an all of part of their own", {"allOf": [common, {"oneOf": [email, phone]}]}),
            ("beside an all of", {"allOf": [common], "oneOf": [email, phone]}),
        ):
            with self.subTest(label):
                sliced = cg.slice_spec(spec_with(json_body(copy.deepcopy(schema))), ["op"])
                flat = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
                self.assertEqual(list(flat["properties"]), ["name", "email", "phone"])
                self.assertEqual(flat["required"], ["name"])
                self.assertEqual(sorted(flat), ["properties", "required", "type"])

    def test_shape_with_a_union_of_its_own_adds_its_fields(self):
        body = json_body({"oneOf": [
            {"type": "object", "properties": {"name": {"type": "string"}}, "oneOf": [
                {"properties": {"email": {"type": "string"}}}, {"properties": {"phone": {"type": "string"}}},
            ]},
            {"type": "object", "properties": {"id": {"type": "string"}}},
        ]})
        schema = operation(cg.slice_spec(spec_with(body), ["op"]), "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["name", "email", "phone", "id"])

    def test_shape_narrowing_a_field_beside_it_leaves_it_as_it_is(self):
        kind = {"type": "string", "enum": ["a", "b"]}
        body = json_body({"type": "object", "properties": {"kind": kind}, "oneOf": [
            {"properties": {"kind": {"type": "string", "enum": ["a"]}, "email": {"type": "string"}}},
            {"properties": {"kind": {"type": "string", "enum": ["b"]}, "phone": {"type": "string"}}},
        ]})
        printed = io.StringIO()
        with contextlib.redirect_stdout(printed):
            sliced = cg.slice_spec(spec_with(body), ["op"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(schema["properties"]["kind"], kind)
        self.assertNotIn("disagree", printed.getvalue())

    def test_union_that_only_constrains_a_plain_object_keeps_its_reference(self):
        item = {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
                "oneOf": [{"required": ["a"]}, {"required": ["b"]}]}
        sliced = cg.slice_spec(spec_with(json_body({"$ref": "#/components/schemas/Item"}), {"Item": item}), ["op"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(schema, {"$ref": "#/components/schemas/Item"})

    def test_union_may_constrain_fields_a_sibling_part_declares(self):
        body = json_body({"allOf": [
            {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "string"}}},
            {"oneOf": [{"required": ["a"]}, {"required": ["b"]}]},
        ]})
        schema = operation(cg.slice_spec(spec_with(body), ["op"]), "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["a", "b"])
        self.assertNotIn("required", schema)

    def test_shapes_that_cannot_be_flattened_leave_one_raw_body(self):
        common = {"type": "object", "properties": {"name": {"type": "string"}}}
        email = {"properties": {"email": {"type": "string"}}}
        for label, schema in (
            ("free-form shape", {**common, "oneOf": [email, {"type": "object"}]}),
            ("shape that is no object", {**common, "oneOf": [email, {"type": "string"}]}),
            ("shape requiring an undeclared field", {**common, "oneOf": [{"required": ["email"]}, {"required": ["name"]}]}),
            ("beside an all of", {"allOf": [common], "oneOf": [email, {"type": "object"}]}),
        ):
            with self.subTest(label):
                sliced = cg.slice_spec(spec_with(json_body(copy.deepcopy(schema))), ["op"])
                kept = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
                self.assertEqual(kept, {"type": "object"})

    def test_all_of_requiring_an_undeclared_field_stays_as_it_is(self):
        schema = {"allOf": [{"type": "object", "properties": {"a": {"type": "string"}}}, {"required": ["b"]}]}
        sliced = cg.slice_spec(spec_with(json_body(copy.deepcopy(schema))), ["op"])
        kept = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(sorted(kept), ["allOf"])

    def test_required_field_of_every_shape_beside_an_envelope_fails(self):
        shape = {"type": "object", "required": ["note"], "properties": {
            "note": {"type": "string"}, "ticket": {"type": "object", "properties": {"s": {"type": "string"}}}}}
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec_with(json_body({"oneOf": [shape, copy.deepcopy(shape)]})), ["op"],
                          body_envelopes=["ticket"])
        self.assertIn("note", str(raised.exception))

    def test_shapes_that_disagree_on_a_field_warn(self):
        body = json_body({"oneOf": [
            {"type": "object", "properties": {"ref": {"type": "string"}, "same": {"type": "string"}}},
            {"type": "object", "properties": {"ref": {"type": "object"},
                                              "same": {"type": "string", "description": "Reads differently"}}},
        ]})
        printed = io.StringIO()
        with contextlib.redirect_stdout(printed):
            sliced = cg.slice_spec(spec_with(body), ["op"])
        self.assertIn("disagree on `ref`", printed.getvalue())
        self.assertNotIn("`same`", printed.getvalue())
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(schema["properties"]["ref"]["type"], "string")

    def test_composed_body_with_a_part_that_is_no_object_stays_as_it_is(self):
        for schema in (
            {"oneOf": [{"type": "object", "properties": {"a": {"type": "string"}}}, {"type": "array", "items": {}}]},
            {"oneOf": [{"type": "object", "properties": {"a": {"type": "string"}}}, {"type": "object"}]},
            {"allOf": [{"type": "object", "properties": {"a": {"type": "string"}}}, {"oneOf": [{"type": "object"}]}]},
        ):
            sliced = cg.slice_spec(spec_with(json_body(copy.deepcopy(schema))), ["op"])
            kept = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
            self.assertEqual(sorted(kept), sorted(schema))

    def test_plain_object_body_keeps_its_reference(self):
        item = {"type": "object", "properties": {"a": {"type": "string"}}}
        sliced = cg.slice_spec(spec_with(json_body({"$ref": "#/components/schemas/Item"}), {"Item": item}), ["op"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(schema, {"$ref": "#/components/schemas/Item"})

    def test_shared_composed_body_is_flattened_per_operation(self):
        shared = {"content": {"application/json": {"schema": {"allOf": [
            {"type": "object", "properties": {"a": {"type": "string"}}},
            {"type": "object", "properties": {"b": {"type": "string"}}},
        ]}}}}
        spec = spec_with({"requestBody": {"$ref": "#/components/requestBodies/Shared"}},
                         requestBodies={"Shared": shared})
        spec["paths"]["/y"] = {"post": {"operationId": "other", "responses": {"204": {"description": "ok"}},
                                        "requestBody": {"$ref": "#/components/requestBodies/Shared"}}}
        sliced = cg.slice_spec(spec, ["op", "other"])
        for name in ("op", "other"):
            schema = operation(sliced, name)["requestBody"]["content"]["application/json"]["schema"]
            self.assertEqual(list(schema["properties"]), ["a", "b"])

    def test_composed_body_can_hold_an_envelope(self):
        ticket = {"type": "object", "properties": {"subject": {"type": "string"}}}
        body = json_body({"allOf": [
            {"type": "object", "properties": {"ticket": {"$ref": "#/components/schemas/Ticket"}}},
            {"type": "object", "properties": {"note": {"type": "string"}}},
        ]})
        sliced = cg.slice_spec(spec_with(body, {"Ticket": ticket}), ["op"], body_envelopes=["ticket"])
        body = operation(sliced, "op")["requestBody"]
        self.assertEqual(body["x-runtara-body-envelope"], "ticket")
        self.assertEqual(body["content"]["application/json"]["schema"], {"$ref": "#/components/schemas/Ticket"})

    def test_envelope_shape_may_constrain_its_fields_with_one_of(self):
        body = json_body({"type": "object", "properties": {"user": {"anyOf": [
            {"type": "object", "properties": {"name": {"type": "string"}, "id": {"type": "string"}},
             "oneOf": [{"required": ["name"]}, {"required": ["id"]}]},
            {"type": "object", "properties": {"email": {"type": "string"}}},
        ]}}})
        sliced = cg.slice_spec(spec_with(body), ["op"], body_envelopes=["user"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["name", "id", "email"])

    def test_envelope_shapes_beside_fields_add_their_own(self):
        ticket = {"type": "object", "required": ["subject"], "properties": {"subject": {"type": "string"}}, "oneOf": [
            {"properties": {"email": {"type": "string"}}}, {"properties": {"phone": {"type": "string"}}},
        ]}
        body = json_body({"type": "object", "properties": {"ticket": {"$ref": "#/components/schemas/Ticket"}}})
        sliced = cg.slice_spec(spec_with(body, {"Ticket": ticket}), ["op"], body_envelopes=["ticket"])
        body = operation(sliced, "op")["requestBody"]
        self.assertEqual(body["x-runtara-body-envelope"], "ticket")
        schema = body["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["subject", "email", "phone"])
        self.assertEqual(schema["required"], ["subject"])

    def test_envelope_that_only_constrains_its_fields_keeps_its_reference(self):
        ticket = {"type": "object", "properties": {"a": {"type": "string"}, "b": {"type": "string"}},
                  "oneOf": [{"required": ["a"]}, {"required": ["b"]}]}
        body = json_body({"type": "object", "properties": {"ticket": {"$ref": "#/components/schemas/Ticket"}}})
        sliced = cg.slice_spec(spec_with(body, {"Ticket": ticket}), ["op"], body_envelopes=["ticket"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(schema, {"$ref": "#/components/schemas/Ticket"})

    def test_envelope_that_cannot_be_flattened_stays_one_raw_input(self):
        ticket = {"type": "object", "properties": {"a": {"type": "string"}},
                  "oneOf": [{"properties": {"b": {"type": "string"}}}, {"type": "object"}]}
        body = json_body({"type": "object", "properties": {"ticket": {"$ref": "#/components/schemas/Ticket"}}})
        sliced = cg.slice_spec(spec_with(body, {"Ticket": ticket}), ["op"], body_envelopes=["ticket"])
        body = operation(sliced, "op")["requestBody"]
        self.assertNotIn("x-runtara-body-envelope", body)
        self.assertEqual(body["content"]["application/json"]["schema"]["properties"]["ticket"], {"type": "object"})

    def test_envelope_shape_requiring_an_undeclared_field_stays_one_input(self):
        body = json_body({"type": "object", "properties": {"user": {"anyOf": [
            {"type": "object", "properties": {"name": {"type": "string"}}}, {"required": ["id"]},
        ]}}})
        sliced = cg.slice_spec(spec_with(body), ["op"], body_envelopes=["user"])
        self.assertNotIn("x-runtara-body-envelope", operation(sliced, "op")["requestBody"])

    def test_envelope_shapes_may_be_composed(self):
        base = {"type": "object", "properties": {"name": {"type": "string"}}}
        body = json_body({"type": "object", "properties": {"user": {"anyOf": [
            {"allOf": [{"$ref": "#/components/schemas/Base"}]},
            {"type": "object", "properties": {"email": {"type": "string"}}},
        ]}}})
        sliced = cg.slice_spec(spec_with(body, {"Base": base}), ["op"], body_envelopes=["user"])
        schema = operation(sliced, "op")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["name", "email"])

    def test_all_of_envelope_merges_its_parts(self):
        # Asana's `{"data": TaskRequest}` where `TaskRequest` is an `allOf` of base + create fields.
        base = {"type": "object", "properties": {"gid": {"type": "string", "readOnly": True}, "name": {"type": "string"}}}
        task = {"allOf": [
            {"$ref": "#/components/schemas/Base"},
            {"type": "object", "required": ["workspace"], "properties": {"workspace": {"type": "string"}}},
        ]}
        body = json_body({"type": "object", "properties": {"data": {"$ref": "#/components/schemas/Task"}}})
        sliced = cg.slice_spec(spec_with(body, {"Base": base, "Task": task}), ["op"], body_envelopes=["data"])
        request_body = operation(sliced, "op")["requestBody"]
        self.assertEqual(request_body["x-runtara-body-envelope"], "data")
        schema = request_body["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["gid", "name", "workspace"])
        self.assertEqual(schema["required"], ["workspace"])

    def test_unflatten_all_of_envelope_stays_one_input(self):
        task = {"allOf": [{"type": "string"}]}
        body = json_body({"type": "object", "properties": {"data": {"$ref": "#/components/schemas/Task"}}})
        sliced = cg.slice_spec(spec_with(body, {"Task": task}), ["op"], body_envelopes=["data"])
        self.assertNotIn("x-runtara-body-envelope", operation(sliced, "op")["requestBody"])

    def test_properties_with_unflatten_all_of_envelope_stays_one_raw_input(self):
        task = {
            "type": "object",
            "properties": {"name": {"type": "string"}},
            "allOf": [{"type": "string"}],
        }
        body = json_body({"type": "object", "properties": {"data": {"$ref": "#/components/schemas/Task"}}})
        sliced = cg.slice_spec(spec_with(body, {"Task": task}), ["op"], body_envelopes=["data"])
        request_body = operation(sliced, "op")["requestBody"]
        self.assertNotIn("x-runtara-body-envelope", request_body)
        self.assertEqual(request_body["content"]["application/json"]["schema"]["properties"]["data"], {"type": "object"})

    def test_nested_all_of_and_one_of_envelope_merges_all_parts(self):
        grandbase = {"type": "object", "properties": {"gid": {"type": "string"}}}
        base = {"allOf": [
            {"$ref": "#/components/schemas/GrandBase"},
            {"type": "object", "properties": {"name": {"type": "string"}}},
        ]}
        task = {
            "allOf": [{"$ref": "#/components/schemas/Base"}],
            "oneOf": [
                {"type": "object", "properties": {"workspace": {"type": "string"}}},
                {"type": "object", "properties": {"parent": {"type": "string"}}},
            ],
        }
        body = json_body({"type": "object", "properties": {"data": {"$ref": "#/components/schemas/Task"}}})
        sliced = cg.slice_spec(
            spec_with(body, {"GrandBase": grandbase, "Base": base, "Task": task}),
            ["op"],
            body_envelopes=["data"],
        )
        request_body = operation(sliced, "op")["requestBody"]
        self.assertEqual(request_body["x-runtara-body-envelope"], "data")
        schema = request_body["content"]["application/json"]["schema"]
        self.assertEqual(list(schema["properties"]), ["gid", "name", "workspace", "parent"])

    def test_unmatched_envelope_fails(self):
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec_with(json_body({"type": "object"})), ["op"], body_envelopes=["tikcet"])
        self.assertIn("tikcet", str(raised.exception))

    def test_required_written_on_a_field_is_dropped(self):
        # UPS's Shipping spec: `required: SecurePINType` on the field itself.
        pin = {"type": "object", "required": ["type"], "properties": {"type": {"type": "string", "required": "type"}}}
        header = {"in": "header", "name": "X-Id", "required": True, "schema": {"type": "string"}}
        body = json_body({"$ref": "#/components/schemas/Pin"})
        body["requestBody"]["required"] = True
        sliced = cg.slice_spec(spec_with({"parameters": [header], **body}, {"Pin": pin}), ["op"])
        kept = sliced["components"]["schemas"]["Pin"]
        self.assertEqual(kept["required"], ["type"])
        self.assertNotIn("required", kept["properties"]["type"])
        op = operation(sliced, "op")
        self.assertIs(op["parameters"][0]["required"], True)
        self.assertIs(op["requestBody"]["required"], True)

    def test_json_schema_list_forms_become_openapi_3(self):
        # Slack's spec: `items: [A, B]` for "A or B", `type: [T, "null"]`, `type: "null"`.
        reply = {"type": "object", "properties": {
            "either": {"items": [{"$ref": "#/components/schemas/A"}, {"type": "null"}]},
            "list": {"type": "array", "items": [{"type": "string"}, {"type": "integer"}]},
            "maybe": {"type": ["string", "null"]},
            "fields": {"type": ["object", "null", "array"], "items": {"type": "object"}},
            "never": {"type": "null"},
        }}
        a = {"type": "object", "properties": {"id": {"type": "string"}}}
        sliced = cg.slice_spec(spec_with(ok_json({"$ref": "#/components/schemas/Reply"}), {"Reply": reply, "A": a}),
                               ["op"])
        fields = sliced["components"]["schemas"]["Reply"]["properties"]
        self.assertEqual(fields["either"], {"anyOf": [{"$ref": "#/components/schemas/A"}], "nullable": True})
        self.assertIn("A", sliced["components"]["schemas"])
        self.assertEqual(fields["list"], {"type": "array", "items": {
            "anyOf": [{"type": "string"}, {"type": "integer", "format": "int64"}]}})
        self.assertEqual(fields["maybe"], {"type": "string", "nullable": True})
        # Each alternative keeps the keywords of its own type.
        self.assertEqual(fields["fields"], {"nullable": True, "anyOf": [
            {"type": "object"}, {"type": "array", "items": {"type": "object"}}]})
        self.assertEqual(fields["never"], {"nullable": True})

    def test_items_listed_beside_a_type_list_stay_the_arrays(self):
        a, b = {"$ref": "#/components/schemas/A"}, {"$ref": "#/components/schemas/B"}
        cases = (
            ({"type": ["array", "null"], "items": [a, b]},
             {"type": "array", "nullable": True, "items": {"anyOf": [a, b]}}),
            ({"type": ["array", "object"], "items": [a, b]},
             {"anyOf": [{"type": "array", "items": {"anyOf": [a, b]}}, {"type": "object"}]}),
            # Only ever null: no empty `anyOf`, which is no valid schema.
            ({"anyOf": [{"type": "null"}]}, {"nullable": True}),
            ({"items": [{"type": "null"}]}, {"nullable": True}),
        )
        for schema, expected in cases:
            spec = {"components": {"schemas": {"X": copy.deepcopy(schema)}}}
            cg.normalize_schemas(spec)
            self.assertEqual(spec["components"]["schemas"]["X"], expected, schema)

    def test_a_const_becomes_an_enum_of_its_value(self):
        # JSON Schema's `const`, which openapi-generator refuses in a 3.0 spec.
        cases = (
            ({"type": "string", "const": "TEXT"}, {"type": "string", "enum": ["TEXT"]}),
            ({"type": "number", "const": 3}, {"type": "number", "enum": [3]}),
            # An enum already says it.
            ({"type": "string", "const": "A", "enum": ["A"]}, {"type": "string", "enum": ["A"]}),
            # A boolean has no enum to list.
            ({"type": "boolean", "const": False}, {"type": "boolean"}),
            # A field named `const` is no keyword.
            ({"type": "object", "properties": {"const": {"type": "string"}}},
             {"type": "object", "properties": {"const": {"type": "string"}}}),
        )
        for schema, expected in cases:
            spec = {"components": {"schemas": {"X": copy.deepcopy(schema)}}}
            cg.normalize_schemas(spec)
            self.assertEqual(spec["components"]["schemas"]["X"], expected, schema)

    def test_a_phrase_naming_an_inline_object_is_spelled_as_its_struct(self):
        # The generator names the struct `ConversationImChannel`; the phrase stays the label.
        holder = {"type": "object", "properties": {"channel": {
            "type": "object", "title": "Conversation IM Channel", "properties": {"id": {"type": "string"}}}}}
        sliced = cg.slice_spec(spec_with(ok_json({"$ref": "#/components/schemas/Holder"}), {"Holder": holder}),
                               ["op"])
        cg.describe_fields(sliced, {})
        channel = sliced["components"]["schemas"]["Holder"]["properties"]["channel"]
        self.assertEqual(channel["title"], "Conversation Im Channel")
        self.assertEqual(channel["x-runtara-label"], "Conversation IM Channel")

    def test_default_response_is_a_response_not_data(self):
        error = {"type": "object", "properties": {"ok": {"$ref": "#/components/schemas/False"}}}
        op = {"responses": {"200": {"description": "ok"}, "default": {"description": "error", "content": {
            "application/json": {"schema": {"$ref": "#/components/schemas/Error"}}}}}}
        sliced = cg.slice_spec(spec_with(op, {"Error": error, "False": {"type": "boolean", "enum": [False]}}),
                               ["op"])
        # The error schema is kept, and the enum it refers to inlined.
        self.assertEqual(sliced["components"]["schemas"]["Error"]["properties"]["ok"],
                         {"type": "boolean", "enum": [False]})

    def test_a_schema_named_required_is_kept(self):
        schema = {"type": "object", "properties": {"id": {"type": "string"}}}
        sliced = cg.slice_spec(spec_with(ok_json({"$ref": "#/components/schemas/required"}), {"required": schema}),
                               ["op"])
        self.assertEqual(sliced["components"]["schemas"]["required"]["properties"], schema["properties"])


class ConnectionPartsTest(unittest.TestCase):
    """Parameters no step input sets: headers the connection sends
    (`connection_headers`) and path parameters pinned to the spec's default
    (`pinned_path_parameters`)."""

    @staticmethod
    def spec() -> dict:
        version = {"in": "path", "name": "version", "required": True,
                   "schema": {"type": "string", "default": "v2409"}}
        trans_id = {"in": "header", "name": "transId", "required": True, "schema": {"type": "string"}}
        shipment = {"in": "path", "name": "id", "required": True, "schema": {"type": "string"}}
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            "/shipments/{version}/void/{id}": {"parameters": [version], "delete": {
                "operationId": "void", "parameters": [trans_id, shipment],
                "responses": {"204": {"description": "ok"}}}},
        }}

    def test_they_are_no_inputs(self):
        sliced = cg.slice_spec(self.spec(), ["void"], connection_headers=["transId"],
                               pinned_path_parameters=["version"])
        self.assertEqual(list(sliced["paths"]), ["/shipments/v2409/void/{id}"])
        item = sliced["paths"]["/shipments/v2409/void/{id}"]
        self.assertEqual(item["parameters"], [])
        self.assertEqual([p["name"] for p in item["delete"]["parameters"]], ["id"])

    def test_pinned_parameter_needs_a_default(self):
        spec = self.spec()
        del spec["paths"]["/shipments/{version}/void/{id}"]["parameters"][0]["schema"]["default"]
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec, ["void"], pinned_path_parameters=["version"])
        self.assertIn("no default", str(raised.exception))

    def test_unmatched_names_fail(self):
        for kwargs, name in (({"connection_headers": ["transID"]}, "transID"),
                             ({"connection_headers": ["id"]}, "id"),
                             ({"connection_parameters": ["id"]}, "id"),
                             ({"pinned_path_parameters": ["transId"]}, "transId")):
            with self.assertRaises(SystemExit) as raised:
                cg.slice_spec(self.spec(), ["void"], **kwargs)
            self.assertIn(f"['{name}']", str(raised.exception))

    def test_credential_parameters_are_no_inputs_in_a_header_or_the_query(self):
        # Slack's `token`: a header on its POST methods, a query parameter on its GET ones.
        def token(where):
            return {"in": where, "name": "token", "required": True, "schema": {"type": "string"}}

        channel = {"in": "query", "name": "channel", "schema": {"type": "string"}}
        spec = {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            "/chat.postMessage": {"post": {"operationId": "post", "parameters": [token("header")],
                                           "responses": {"200": {"description": "ok"}}}},
            "/conversations.history": {"get": {"operationId": "history", "parameters": [token("query"), channel],
                                               "responses": {"200": {"description": "ok"}}}},
        }}
        sliced = cg.slice_spec(spec, ["post", "history"], connection_parameters=["token"])
        self.assertEqual(operation(sliced, "post")["parameters"], [])
        self.assertEqual([p["name"] for p in operation(sliced, "history")["parameters"]], ["channel"])
        # `connection_headers` stays header-only.
        with self.assertRaises(SystemExit):
            cg.slice_spec(self.spec(), ["void"], connection_headers=["id"])


class ConnectionPathPrefixTest(unittest.TestCase):
    """`connection_path_prefix`: the start of every path, whose values the
    connection's base URL carries (BigCommerce's `/stores/{store_hash}`)."""

    PREFIX = "/stores/{store_hash}"

    @staticmethod
    def spec() -> dict:
        def path(name):
            return {"in": "path", "name": name, "required": True, "schema": {"type": "string"}}

        ok = {"200": {"description": "ok"}}
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            # Declared on the path item, as BigCommerce does.
            "/stores/{store_hash}/v2/orders/{order_id}": {
                "parameters": [path("store_hash"), path("order_id")],
                "get": {"operationId": "getOrder", "responses": ok}},
            # Declared on the operation.
            "/stores/{store_hash}/v3/catalog/products": {
                "get": {"operationId": "getProducts", "responses": ok, "parameters": [
                    path("store_hash"), {"in": "query", "name": "sku", "schema": {"type": "string"}}]}},
            "/stores/{store_hash}": {"get": {"operationId": "getStore", "responses": ok,
                                             "parameters": [path("store_hash")]}},
            "/v2/time": {"get": {"operationId": "getTime", "responses": ok}},
            "/stores/{store_hash}x/v2/time": {"get": {"operationId": "getOther", "responses": ok,
                                                      "parameters": [path("store_hash")]}},
        }}

    def test_the_prefix_is_cut_and_names_no_input(self):
        sliced = cg.slice_spec(self.spec(), ["getOrder", "getProducts", "getStore"],
                               connection_path_prefix=self.PREFIX)
        self.assertEqual(sorted(sliced["paths"]), ["/", "/v2/orders/{order_id}", "/v3/catalog/products"])
        self.assertEqual([p["name"] for p in sliced["paths"]["/v2/orders/{order_id}"]["parameters"]],
                         ["order_id"])
        self.assertEqual([p["name"] for p in operation(sliced, "getProducts")["parameters"]], ["sku"])
        self.assertEqual(operation(sliced, "getStore")["parameters"], [])

    def test_every_path_must_start_with_it(self):
        for op in ("getTime", "getOther"):
            with self.assertRaises(SystemExit) as raised:
                cg.slice_spec(self.spec(), [op], connection_path_prefix=self.PREFIX)
            self.assertIn("does not start with connection_path_prefix", str(raised.exception))

    def test_its_names_must_be_path_parameters(self):
        spec = self.spec()
        del spec["paths"]["/stores/{store_hash}"]["get"]["parameters"]
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec, ["getStore"], connection_path_prefix=self.PREFIX)
        self.assertIn("['store_hash'], which are no path parameters", str(raised.exception))

    def test_it_must_be_a_path_naming_a_parameter(self):
        for prefix in ("stores/{store_hash}", "/stores/{store_hash}/", "/stores", "/stores/{store_hash}?x=1"):
            with self.assertRaises(SystemExit) as raised:
                cg.slice_spec(self.spec(), ["getOrder"], connection_path_prefix=prefix)
            self.assertIn("is no path starting with", str(raised.exception))

    def test_it_applies_to_every_spec(self):
        store = {"in": "path", "name": "store_hash", "required": True, "schema": {"type": "string"}}
        reply = {"Reply": {"type": "object", "properties": {"id": {"type": "integer"}}}}
        sliced = merge(("Orders", "getOrders", merge_spec("/stores/{store_hash}/v2/orders", "getOrders", reply,
                                                          servers=("https://api.example.com",), parameters=[store])),
                       ("Products", "getProducts", merge_spec("/stores/{store_hash}/v3/products", "getProducts",
                                                              reply, servers=("https://api.example.com",),
                                                              parameters=[store])),
                       connection_path_prefix=self.PREFIX)
        self.assertEqual(sorted(sliced["paths"]), ["/v2/orders", "/v3/products"])
        self.assertEqual(operation(sliced, "getOrders")["parameters"], [])


class PlainSummaryTest(unittest.TestCase):
    """A step's plain sentence for people, beside its description."""

    def test_a_plain_description_needs_no_summary(self):
        self.assertIsNone(cg.plain_summary("Create Refund", "Refund all or part of a payment."))

    def test_the_first_sentence_of_developer_docs(self):
        self.assertEqual(
            cg.plain_summary("List Threads", "Lists the threads in the user's mailbox. For more "
                             "information, see [Manage threads](https://example.com/threads)."),
            "Lists the threads in the user's mailbox.",
        )
        self.assertEqual(
            cg.plain_summary("Create a project", "Required scope: `projects:write` Create a new "
                             "project in a workspace or team. Every project is required to be created."),
            "Create a new project in a workspace or team.",
        )

    def test_none_where_the_first_sentence_is_jargon_too(self):
        for description in (
            "A specific, existing task can be updated by making a PUT request on the URL for it. More.",
            "Field  Required Scope\n`team`  `teams:read`",
            "Returns the `X-Message-Id` of the sent mail. See the docs.",
            "Creating a conversation in chatwoot requires a source id. More text here.",
        ):
            self.assertIsNone(cg.plain_summary("Step", description), description)

    def test_a_brand_written_in_camel_case_is_plain(self):
        self.assertTrue(cg.plain("List your return policies for an eBay marketplace."))
        self.assertFalse(cg.plain("Returns the compact records for all teams."))

    def test_none_where_it_only_repeats_the_label(self):
        self.assertIsNone(cg.plain_summary("Get user", "Get user. Returns the `user` object."))

    def test_the_connector_s_own_wins_and_empty_means_none(self):
        self.assertEqual(cg.plain_summary("Step", "anything", "Find orders by customer."),
                         "Find orders by customer.")
        self.assertIsNone(cg.plain_summary("Step", "Lists the threads. See `x`.", ""))

    def test_summaries_set_each_operation_and_refuse_unknown_names(self):
        spec = {"paths": {"/a": {"get": {"operationId": "listA", "x-runtara-summary": "List A",
                                         "description": "Lists the things. Uses `cursor`."}},
                          "/b": {"post": {"operationId": "makeB", "x-runtara-summary": "Make B",
                                          "description": "`POST` it."}}}}
        self.assertTrue(cg.plain_summaries(spec, {"makeB": "Make a new thing."}))
        self.assertEqual(spec["paths"]["/a"]["get"]["x-runtara-plain"], "Lists the things.")
        self.assertEqual(spec["paths"]["/b"]["post"]["x-runtara-plain"], "Make a new thing.")
        with self.assertRaises(SystemExit):
            cg.plain_summaries(spec, {"nope": "x"})


class HtmlDescriptionsTest(unittest.TestCase):
    """`html_descriptions` turns a vendor's HTML descriptions (eBay's) into the
    plain text the step editor shows."""

    def test_html_becomes_plain_text(self):
        cases = (
            ("The <strong>SKU</strong> of the item.", "The SKU of the item."),
            ("One.<br>Two.<br/>Three.", "One.\nTwo.\nThree."),
            ("<p>First.</p><p>Second.</p>", "First.\n\nSecond."),
            ("Values: <ul><li>A</li><li>B</li></ul>Then.", "Values:\n\n- A\n- B\n\nThen."),
            ("Set <code>en-US</code>.", "Set `en-US`."),
            ('See <a href="/api-docs/sell/static/x.html" target="_blank">Publishing offers</a>.',
             "See Publishing offers."),
            ("A &amp; B &lt;5&gt; &quot;x&quot;", 'A & B <5> "x"'),
            ("Spread\n   over\tlines", "Spread over lines"),
            # A `<` that starts no HTML element is text: a placeholder, a typo.
            ("filter=creationdate:[<start>..<end>]", "filter=creationdate:[<start>..<end>]"),
            ("<This type is used by <b>updateOffer</b>.", "<This type is used by updateOffer."),
            ("x < 5 and y<3", "x < 5 and y<3"),
            # A `<pre>` block keeps its lines and indentation.
            ('<p>Example:</p><pre>{\n  "Brand": ["GoPro"],\n  "Type": ["Camera"]\n}</pre>Done.',
             'Example:\n\n{\n  "Brand": ["GoPro"],\n  "Type": ["Camera"]\n}\n\nDone.'),
            ("<pre>a <b>b</b>\n  c</pre>", "a b\n  c"),
            # eBay closes the block before its `<code>`.
            ("As follows: <br> <pre><code>{<br> \"a\": 1<br> } </pre></code>Then.",
             'As follows:\n\n{\n "a": 1\n }\n\nThen.'),
        )
        for html_text, plain in cases:
            with self.subTest(html_text):
                self.assertEqual(cg.plain_text(html_text), plain)

    def test_descriptions_and_summaries_change_and_data_keeps_its_text(self):
        body = json_body({"type": "object", "properties": {
            "default": {"type": "string", "description": "A <b>default</b> field."},
            "note": {"type": "string", "description": "<i>Note</i>.", "example": "<b>kept</b>",
                     "enum": ["<b>kept</b>"], "default": "<b>kept</b>"},
        }})
        spec = {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {"/items": {"post": {
            "operationId": "create", "summary": "Create <code>items</code>", "description": "Creates.<br>Then.",
            "parameters": [{"in": "query", "name": "q", "description": "A <b>query</b>.", "schema": {"type": "string"}}],
            **body, "responses": {"200": {"description": "<p>Created.</p>"}}}}}}
        sliced = cg.slice_specs([({"operations": ["create"]}, spec)], {"html_descriptions": True})
        op = operation(sliced, "create")
        self.assertEqual((op["summary"], op["description"]), ("Create `items`", "Creates.\nThen."))
        self.assertEqual(op["parameters"][0]["description"], "A query.")
        self.assertEqual(op["responses"]["200"]["description"], "Created.")
        properties = op["requestBody"]["content"]["application/json"]["schema"]["properties"]
        self.assertEqual(properties["default"]["description"], "A default field.")
        self.assertEqual(properties["note"], {"type": "string", "description": "Note.", "example": "<b>kept</b>",
                                              "enum": ["<b>kept</b>"], "default": "<b>kept</b>"})
        # Off unless asked for.
        plain = cg.slice_specs([({"operations": ["create"]}, copy.deepcopy(spec))], {})
        self.assertEqual(operation(plain, "create")["description"], "Creates.<br>Then.")


class ScalarAllOfTest(unittest.TestCase):
    """An `allOf` of a scalar `$ref` and fragments that only describe it is
    that scalar (PayPal's `cancel_url`), which openapi-generator otherwise
    types as a bare `Option`."""

    @staticmethod
    def sliced(field: dict, extra_schemas: dict = ()) -> dict:
        spec = {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {"/x": {"get": {
            "operationId": "x", **ok_json({"$ref": "#/components/schemas/Context"})}}},
            "components": {"schemas": {
                "url": {"type": "string", "format": "uri", "maxLength": 2000, "description": "Describes the URL."},
                "Address": {"type": "object", "properties": {"line": {"type": "string"}}},
                "Context": {"type": "object", "properties": {"cancel_url": field}},
                **dict(extra_schemas),
            }}}
        return cg.slice_spec(spec, ["x"])

    def field(self, sliced: dict) -> dict:
        return sliced["components"]["schemas"]["Context"]["properties"]["cancel_url"]

    def test_the_scalar_takes_the_fragments_and_the_fields_own_words(self):
        sliced = self.sliced({"allOf": [{"$ref": "#/components/schemas/url"},
                                        {"description": "Where the customer goes back.", "format": "uri"}]})
        self.assertEqual(self.field(sliced), {"type": "string", "format": "uri", "maxLength": 2000,
                                              "description": "Where the customer goes back."})
        # The scalar's own schema is used nowhere else now.
        self.assertNotIn("url", sliced["components"]["schemas"])
        # A description beside the `allOf` is the field's.
        sliced = self.sliced({"description": "Beside.", "allOf": [{"$ref": "#/components/schemas/url"},
                                                                  {"description": "Inside."}]})
        self.assertEqual(self.field(sliced)["description"], "Beside.")

    def test_an_enum_written_in_parts_is_inlined_where_it_is_used(self):
        # Shippo's `CustomsDeclarationIncotermEnum`. Left a `$ref`, it would be
        # rendered as a type the generated code does not declare.
        sliced = self.sliced({"$ref": "#/components/schemas/IncotermEnum"}, {
            "Incoterm": {"type": "string", "description": "The incoterm."},
            "IncotermEnum": {"allOf": [{"$ref": "#/components/schemas/Incoterm"}, {"enum": ["DDP", "DAP"]}]},
        })
        self.assertEqual(self.field(sliced), {"type": "string", "description": "The incoterm.",
                                              "enum": ["DDP", "DAP"]})
        self.assertNotIn("IncotermEnum", sliced["components"]["schemas"])

    def test_an_allof_with_a_shape_of_its_own_stays(self):
        for field in (
            {"allOf": [{"$ref": "#/components/schemas/Address"}, {"description": "Billing."}]},
            {"allOf": [{"$ref": "#/components/schemas/url"}, {"properties": {"a": {"type": "string"}}}]},
            {"allOf": [{"$ref": "#/components/schemas/url"}, {"type": "integer"}]},
        ):
            with self.subTest(field):
                self.assertIn("allOf", self.field(self.sliced(copy.deepcopy(field))))


class ParameterKeywordsTest(unittest.TestCase):
    """Schema keywords written on a parameter go in its schema (PayPal's
    disputes spec puts `enum` beside `schema`, which fails validation)."""

    def test_keywords_move_into_the_schema_and_the_schema_wins(self):
        state = {"in": "query", "name": "dispute_state", "enum": ["OPEN", "RESOLVED"], "format": "x",
                 "schema": {"type": "string", "format": "kept"}}
        spec = {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {"/d": {"get": {
            "operationId": "list", "parameters": [state], "responses": {"200": {"description": "ok"}}}}}}
        parameter = operation(cg.slice_spec(spec, ["list"]), "list")["parameters"][0]
        self.assertEqual(parameter, {"in": "query", "name": "dispute_state",
                                     "schema": {"type": "string", "format": "kept", "enum": ["OPEN", "RESOLVED"]}})


class ServerTest(unittest.TestCase):
    """`server` gives specs that list different servers (PayPal's) one."""

    def test_the_server_replaces_each_specs_servers(self):
        specs = (("Orders", "orders", merge_spec("/v2/orders", "orders", MergeTest.schemas("e"),
                                                 servers=("https://api-m.paypal.com",))),
                 ("Tracking", "tracking", merge_spec("/v1/trackers", "tracking", MergeTest.schemas("e"),
                                                     servers=("https://api-m.sandbox.paypal.com",
                                                              "https://api-m.paypal.com"))))
        with self.assertRaises(SystemExit):
            merge(*specs)
        merged = merge(*specs, server="https://api-m.paypal.com/")
        self.assertEqual(merged["servers"], [{"url": "https://api-m.paypal.com"}])
        self.assertEqual(sorted(merged["paths"]), ["/v1/trackers", "/v2/orders"])
        for server in ("http://api-m.paypal.com", "api-m.paypal.com", "https://{env}.paypal.com"):
            with self.subTest(server), self.assertRaises(SystemExit):
                merge(*specs, server=server)

    def test_a_spec_whose_paths_are_relative_to_another_path_is_refused(self):
        # `/orders` under `https://api.example.com/v2` is `/v2/orders`: a
        # `server` without the `/v2` would send it to `/orders`.
        specs = (("Orders", "orders", merge_spec("/orders", "orders", MergeTest.schemas("e"),
                                                 servers=("https://api.example.com/v2",))),
                 ("Items", "items", merge_spec("/items", "items", MergeTest.schemas("e"),
                                               servers=("https://sandbox.example.com/v2",))))
        with self.assertRaises(SystemExit) as raised:
            merge(*specs, server="https://api.example.com")
        self.assertIn("lists `https://api.example.com/v2`", str(raised.exception))
        merged = merge(*specs, server="https://api.example.com/v2/")
        self.assertEqual(merged["servers"], [{"url": "https://api.example.com/v2"}])


class NoContentTest(unittest.TestCase):
    """A 204 (No Content) has no body, whatever the spec gives it."""

    def test_a_204_declares_no_output(self):
        error = {"content": {"application/json": {"schema": {"$ref": "#/components/schemas/Error"}}}}
        spec = {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {"/items/{id}": {
            "delete": {"operationId": "remove", "parameters": [
                {"in": "path", "name": "id", "required": True, "schema": {"type": "string"}}],
                "responses": {"204": {"description": "Deleted", **error},
                              "404": {"$ref": "#/components/responses/NotFound"}}}}},
            "components": {"schemas": {"Error": {"type": "object", "properties": {"code": {"type": "string"}}}},
                           "responses": {"NotFound": {"description": "Not found", **error}}}}
        sliced = cg.slice_specs([({"operations": ["remove"]}, spec)], {})
        responses = operation(sliced, "remove")["responses"]
        self.assertEqual(responses["204"], {"description": "Deleted"})
        # Error answers keep their schema.
        self.assertIn("Error", sliced["components"]["schemas"])


class InputTypesTest(unittest.TestCase):
    """`input_types` retypes the inputs a vendor's spec types wrongly."""

    @staticmethod
    def spec() -> dict:
        ts = {"in": "query", "name": "ts", "description": "Message timestamp.", "schema": {"type": "number"}}
        body = json_body({"type": "object", "properties": {
            "ts": {"type": "number", "description": "Message to delete."}, "channel": {"type": "string"}}})
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            "/replies": {"get": {"operationId": "replies", "parameters": [ts],
                                 "responses": {"200": {"description": "ok"}}}},
            "/delete": {"post": {"operationId": "delete", **body, "responses": {"200": {"description": "ok"}}}},
        }}

    def slice(self, input_types: dict) -> dict:
        return cg.slice_specs([({"operations": ["replies", "delete"]}, self.spec())], {"input_types": input_types})

    def test_parameters_and_body_fields_are_retyped(self):
        sliced = self.slice({"ts": "string"})
        self.assertEqual(operation(sliced, "replies")["parameters"][0]["schema"],
                         {"type": "string"})
        body = operation(sliced, "delete")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(body["properties"]["ts"], {"type": "string", "description": "Message to delete."})
        self.assertEqual(body["properties"]["channel"], {"type": "string"})

    def test_a_schema_replaces_the_type(self):
        sliced = self.slice({"ts": {"type": "array", "items": {"type": "string"}}})
        self.assertEqual(operation(sliced, "replies")["parameters"][0]["schema"],
                         {"type": "array", "items": {"type": "string"}})

    def test_a_schema_with_a_description_replaces_the_vendors(self):
        sliced = self.slice({"ts": {"type": "string", "description": "Message ID."}})
        body = operation(sliced, "delete")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(body["properties"]["ts"], {"type": "string", "description": "Message ID."})

    def test_a_name_no_input_has_fails(self):
        with self.assertRaises(SystemExit) as raised:
            self.slice({"ts": "string", "thread_ts": "string"})
        self.assertIn("['thread_ts']", str(raised.exception))


class FieldTypesTest(unittest.TestCase):
    """`field_types` retypes a schema's property, such as one inside the items
    of a request-body array, which `input_types` cannot reach."""

    APPEND = {"type": "object", "additionalProperties": {"type": "boolean"}}

    @staticmethod
    def spec() -> dict:
        body = json_body({"type": "object", "properties": {
            "data": {"type": "array", "items": {"$ref": "#/components/schemas/Record"}}}})
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            "/records": {"put": {"operationId": "update", **body, "responses": {"200": {"description": "ok"}}}},
        }, "components": {"schemas": {"Record": {"type": "object", "properties": {
            "$append_values": {"type": "string", "maxLength": 10, "examples": ["true"],
                               "description": "Append values."},
            "id": {"type": "string"},
            "lines": {"type": "array", "items": {"type": "object", "properties": {
                "image": {"type": "object", "properties": {"id": {"type": "integer"}}}}}}}}}}}

    def slice(self, field_types: dict) -> dict:
        return cg.slice_specs([({"operations": ["update"]}, self.spec())], {"field_types": field_types})

    def test_the_property_takes_the_schema_and_keeps_its_description(self):
        record = self.slice({"Record": {"$append_values": self.APPEND}})["components"]["schemas"]["Record"]
        self.assertEqual(record["properties"]["$append_values"], {**self.APPEND, "description": "Append values."})
        self.assertEqual(record["properties"]["id"], {"type": "string"})

    def test_a_type_name_replaces_the_type(self):
        record = self.slice({"Record": {"id": "integer"}})["components"]["schemas"]["Record"]
        self.assertEqual(record["properties"]["id"], {"type": "integer"})

    def test_a_schema_inside_another_is_named_by_its_path(self):
        # WooCommerce's `shop_order.line_items.items.image`.
        record = self.slice({"Record.lines.items.image": {"id": {"description": "Any id."}}})[
            "components"]["schemas"]["Record"]
        image = record["properties"]["lines"]["items"]["properties"]["image"]
        self.assertEqual(image["properties"]["id"], {"description": "Any id."})

    def test_a_dotted_component_name_and_a_property_called_items_are_reached(self):
        sliced = {"components": {"schemas": {
            "Order.Line": {"type": "object", "properties": {"id": {"type": "integer"}}},
            "Cart": {"type": "object", "properties": {
                "items": {"type": "object", "properties": {"sku": {"type": "integer"}}},
                "lines": {"type": "array", "items": {"type": "object", "properties": {"sku": {"type": "integer"}}}},
            }},
        }}}
        cg.retype_fields(sliced, {"Order.Line": {"id": "string"}, "Cart.items": {"sku": "string"},
                                  "Cart.lines.items": {"sku": "string"}})
        schemas = sliced["components"]["schemas"]
        self.assertEqual(schemas["Order.Line"]["properties"]["id"], {"type": "string"})
        self.assertEqual(schemas["Cart"]["properties"]["items"]["properties"]["sku"], {"type": "string"})
        self.assertEqual(schemas["Cart"]["properties"]["lines"]["items"]["properties"]["sku"], {"type": "string"})

    def test_an_unknown_schema_or_property_fails(self):
        for field_types, named in (({"Reply": {"id": "string"}}, "`Reply`"),
                                   ({"Record": {"id": "string", "note": "string"}}, "['note']"),
                                   ({"Record.lines.items.photo": {"id": "string"}}, "`Record.lines.items.photo`"),
                                   ({"Record.lines.image": {"id": "string"}}, "`Record.lines.image`")):
            with self.subTest(named), self.assertRaises(SystemExit) as raised:
                self.slice(field_types)
            self.assertIn(named, str(raised.exception))


class TitleTypesTest(unittest.TestCase):
    """`title_types` gives a string schema the type its title names
    (BigCommerce's `type: string, title: float`)."""

    @staticmethod
    def spec() -> dict:
        def amount(**extra):
            return {"type": "string", "title": "float", "description": "Money.", **extra}

        product = {"type": "object", "properties": {
            "price": amount(),
            "sale_price": amount(nullable=True),
            "name": {"type": "string", "title": "Product name"},
            "sku": {"type": "string", "title": "float label kept on another type"},
        }}
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            "/products": {"get": {
                "operationId": "list",
                "parameters": [{"in": "query", "name": "min_price", "schema": amount()}],
                **ok_json({"$ref": "#/components/schemas/Product"})}},
        }, "components": {"schemas": {"Product": product}}}

    def sliced(self, title_types: dict) -> dict:
        return cg.slice_specs([({"operations": ["list"]}, self.spec())], {"title_types": title_types})

    def test_every_string_with_the_title_gets_the_type(self):
        sliced = self.sliced({"float": {"type": "number", "format": "double"}})
        properties = sliced["components"]["schemas"]["Product"]["properties"]
        self.assertEqual(properties["price"], {"type": "number", "format": "double", "description": "Money."})
        self.assertEqual(properties["sale_price"], {"type": "number", "format": "double", "description": "Money.",
                                                    "nullable": True})
        self.assertEqual(properties["name"], {"type": "string", "title": "Product name"})
        self.assertEqual(operation(sliced, "list")["parameters"][0]["schema"]["type"], "number")

    def test_a_title_no_schema_has_fails(self):
        with self.assertRaises(SystemExit) as raised:
            self.sliced({"double": "number"})
        self.assertIn("['double']", str(raised.exception))


class NullableAsTypeListsTest(unittest.TestCase):
    """openapi-generator ignores `nullable` in a 3.1 document, so a 3.1 slice
    is rendered with its nullable fields written as 3.1 writes them."""

    def test_a_nullable_type_becomes_a_type_list(self):
        sliced = {"openapi": "3.1.0", "components": {"schemas": {"Variant": {"type": "object", "properties": {
            "price": {"type": "number", "nullable": True, "description": "Falls back when null."},
            "sku": {"type": "string"},
            "owner": {"allOf": [{"$ref": "#/components/schemas/Owner"}], "nullable": True},
        }}}}}
        copied = cg.nullable_as_type_lists(sliced)
        properties = copied["components"]["schemas"]["Variant"]["properties"]
        self.assertEqual(properties["price"], {"type": ["number", "null"], "description": "Falls back when null."})
        self.assertEqual(properties["sku"], {"type": "string"})
        # Without a type of its own there is no list to write it in.
        self.assertEqual(properties["owner"], {"allOf": [{"$ref": "#/components/schemas/Owner"}], "nullable": True})
        # The slice itself is left as `fetch` wrote it.
        self.assertIs(sliced["components"]["schemas"]["Variant"]["properties"]["price"]["nullable"], True)


class CommaQueryArraysTest(unittest.TestCase):
    """`comma_separated_query_arrays` sends every array query parameter as
    `ids=1,2` (BigCommerce's `id:in=4,5,6`), whatever the spec says."""

    @staticmethod
    def spec(*parameters) -> dict:
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            "/products": {"get": {"operationId": "list", "parameters": list(parameters),
                                  "responses": {"200": {"description": "ok"}}}},
        }}

    def test_array_query_parameters_are_not_exploded(self):
        ids = {"in": "query", "name": "id:in", "schema": {"type": "array", "items": {"type": "integer"}}}
        include = {"in": "query", "name": "include", "explode": True,
                   "schema": {"type": "array", "items": {"type": "string"}}}
        sku = {"in": "query", "name": "sku", "schema": {"type": "string"}}
        sliced = cg.slice_specs([({"operations": ["list"]}, self.spec(ids, include, sku))],
                                {"comma_separated_query_arrays": True})
        parameters = {p["name"]: p for p in operation(sliced, "list")["parameters"]}
        self.assertIs(parameters["id:in"]["explode"], False)
        self.assertIs(parameters["include"]["explode"], False)
        self.assertNotIn("explode", parameters["sku"])

    def test_a_parameter_input_types_makes_a_list_is_sent_as_one(self):
        # BigCommerce's inventory spec types `variant_id:in` as one integer,
        # though it takes "a list of `variant_id` separated by comma".
        variants = {"in": "query", "name": "variant_id:in", "schema": {"type": "integer"}}
        sliced = cg.slice_specs([({"operations": ["list"]}, self.spec(variants))], {
            "comma_separated_query_arrays": True,
            "input_types": {"variant_id:in": {"type": "array", "items": {"type": "integer"}}},
        })
        parameter = operation(sliced, "list")["parameters"][0]
        self.assertEqual(parameter["schema"]["type"], "array")
        self.assertIs(parameter["explode"], False)

    def test_it_needs_an_array_query_parameter(self):
        sku = {"in": "query", "name": "sku", "schema": {"type": "string"}}
        with self.assertRaises(SystemExit):
            cg.slice_specs([({"operations": ["list"]}, self.spec(sku))], {"comma_separated_query_arrays": True})


class Swagger2Test(unittest.TestCase):
    """A Swagger 2.0 spec is converted to OpenAPI 3 before it is sliced."""

    @staticmethod
    def spec() -> dict:
        token = {"in": "header", "name": "token", "type": "string", "required": True}
        return {
            "swagger": "2.0", "info": {"title": "Slack Web API", "version": "1.7.0"},
            "host": "slack.com", "basePath": "/api", "schemes": ["https"],
            "securityDefinitions": {"slackAuth": {"type": "oauth2", "flow": "accessCode",
                                                  "authorizationUrl": "https://slack.com/oauth/authorize",
                                                  "tokenUrl": "https://slack.com/api/oauth.access",
                                                  "scopes": {"chat:write": "chat:write"}}},
            "paths": {
                "/chat.postMessage": {"post": {
                    "operationId": "post",
                    "consumes": ["application/x-www-form-urlencoded", "application/json"],
                    "produces": ["application/json"],
                    "parameters": [
                        token,
                        {"in": "formData", "name": "channel", "type": "string", "required": True,
                         "description": "Channel to send to."},
                        {"in": "formData", "name": "unfurl_links", "type": "boolean"},
                    ],
                    "responses": {
                        "200": {"description": "ok", "schema": {"$ref": "#/definitions/Posted"},
                                "examples": {"application/json": {"ok": True, "ts": "1712345678.000100"}}},
                        "default": {"description": "error", "schema": {"$ref": "#/definitions/Error"}},
                    },
                }},
                "/conversations.history": {"get": {
                    "operationId": "history",
                    "parameters": [
                        {"in": "query", "name": "channel", "type": "string"},
                        {"in": "query", "name": "types", "type": "array", "items": {"type": "string"}},
                        {"in": "query", "name": "ids", "type": "array", "items": {"type": "integer"},
                         "collectionFormat": "multi"},
                    ],
                    "responses": {"200": {"description": "ok", "schema": {"type": "object"}}},
                }},
                "/files.remote.add": {"post": {
                    "operationId": "formOnly",
                    "consumes": ["application/x-www-form-urlencoded"],
                    "parameters": [{"in": "formData", "name": "title", "type": "string"}],
                    "responses": {"200": {"description": "ok"}},
                }},
                "/items": {"put": {
                    "operationId": "put",
                    "parameters": [{"in": "body", "name": "item", "required": True,
                                    "schema": {"$ref": "#/definitions/Posted"}}],
                    "responses": {"204": {"description": "ok"}},
                }},
            },
            "definitions": {
                "Posted": {"type": "object", "properties": {
                    "ok": {"type": "boolean"}, "ts": {"type": "string", "x-nullable": True}}},
                "Error": {"type": "object", "properties": {"error": {"type": "string"}}},
            },
        }

    def test_servers_components_and_security(self):
        converted = cg.convert_swagger2(self.spec())
        self.assertEqual(converted["openapi"], "3.0.3")
        self.assertEqual(converted["servers"], [{"url": "https://slack.com/api"}])
        self.assertEqual(sorted(converted["components"]["schemas"]), ["Error", "Posted"])
        self.assertEqual(converted["components"]["schemas"]["Posted"]["properties"]["ts"],
                         {"type": "string", "nullable": True})
        self.assertEqual(converted["components"]["securitySchemes"]["slackAuth"]["flows"]["authorizationCode"]
                         ["tokenUrl"], "https://slack.com/api/oauth.access")

    def test_form_parameters_become_a_body_in_every_media_type(self):
        post = cg.convert_swagger2(self.spec())["paths"]["/chat.postMessage"]["post"]
        self.assertEqual([p["name"] for p in post["parameters"]], ["token"])
        self.assertEqual(post["parameters"][0]["schema"], {"type": "string"})
        schema = {"type": "object", "required": ["channel"], "properties": {
            "channel": {"type": "string", "description": "Channel to send to."},
            "unfurl_links": {"type": "boolean"}}}
        self.assertEqual(post["requestBody"], {"required": True, "content": {
            "application/x-www-form-urlencoded": {"schema": schema}, "application/json": {"schema": schema}}})
        self.assertEqual(post["responses"]["200"]["content"]["application/json"], {
            "schema": {"$ref": "#/components/schemas/Posted"},
            "example": {"ok": True, "ts": "1712345678.000100"}})
        self.assertEqual(post["responses"]["default"]["content"]["application/json"]["schema"],
                         {"$ref": "#/components/schemas/Error"})

    def test_body_parameter_and_query_arrays(self):
        converted = cg.convert_swagger2(self.spec())
        put = converted["paths"]["/items"]["put"]
        self.assertEqual(put["requestBody"], {"required": True, "content": {
            "application/json": {"schema": {"$ref": "#/components/schemas/Posted"}}}})
        channel, types, ids = converted["paths"]["/conversations.history"]["get"]["parameters"]
        # Swagger 2.0 sends arrays comma-separated unless `collectionFormat: multi`.
        self.assertEqual((types["style"], types["explode"]), ("form", False))
        self.assertEqual((ids["style"], ids["explode"]), ("form", True))
        self.assertNotIn("style", channel)

    def test_a_parameter_keeps_its_input_name(self):
        spec = self.spec()
        spec["paths"]["/conversations.history"]["get"]["parameters"][0][cg.INPUT_NAME] = "conversation"
        channel = cg.convert_swagger2(spec)["paths"]["/conversations.history"]["get"]["parameters"][0]
        self.assertEqual(channel[cg.INPUT_NAME], "conversation")
        self.assertNotIn(cg.INPUT_NAME, channel["schema"])

    def test_slices_like_an_openapi_3_spec(self):
        sliced = cg.slice_spec(self.spec(), ["post", "history"], connection_parameters=["token"])
        self.assertEqual(sliced["servers"], [{"url": "https://slack.com/api"}])
        post = operation(sliced, "post")
        self.assertEqual(post["parameters"], [])
        # The JSON alternative of the form body is kept.
        self.assertEqual(list(post["requestBody"]["content"]), ["application/json"])
        self.assertEqual(sorted(sliced["components"]["schemas"]), ["Error", "Posted"])
        self.assertEqual(cg.response_examples(sliced), {"post": {"ok": True, "ts": "1712345678.000100"}})

    def test_form_only_operations_become_form_bodies(self):
        sliced = cg.slice_spec(self.spec(), ["formOnly"])
        body = operation(sliced, "formOnly")["requestBody"]
        self.assertEqual(list(body["content"]), ["application/x-www-form-urlencoded"])
        self.assertTrue(body["x-runtara-form-body"])

    def test_multipart_file_upload_operations_are_refused(self):
        spec = self.spec()
        spec["paths"]["/files.upload"] = {"post": {
            "operationId": "upload",
            "parameters": [{"in": "formData", "name": "file", "type": "file", "required": True}],
            "responses": {"200": {"description": "ok"}},
        }}
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec, ["upload"])
        self.assertIn("only JSON and application/x-www-form-urlencoded bodies", str(raised.exception))

    def test_collection_formats_without_an_openapi_3_form(self):
        spec = self.spec()
        spec["paths"]["/conversations.history"]["get"]["parameters"][1]["collectionFormat"] = "tsv"
        with self.assertRaises(SystemExit) as raised:
            cg.convert_swagger2(spec)
        self.assertIn("tsv", str(raised.exception))
        spec["paths"]["/conversations.history"]["get"]["parameters"][1]["collectionFormat"] = "pipes"
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec, ["history"])
        self.assertIn("pipeDelimited", str(raised.exception))


def merge_spec(path: str, op_id: str, schemas: dict, root: str = "Reply", servers=("https://example.com/api",),
               parameters=()) -> dict:
    return {"openapi": "3.0.1", "info": {"title": op_id, "version": "1"},
            "servers": [{"url": url} for url in servers],
            "paths": {path: {"get": {"operationId": op_id, "parameters": list(parameters),
                                     **ok_json({"$ref": f"#/components/schemas/{root}"})}}},
            "components": {"schemas": schemas}}


def merge(*specs, **config) -> dict:
    """`slice_specs` over `(name, operationId, spec)` triples."""
    return cg.slice_specs([({"name": name, "operations": [op_id]}, spec) for name, op_id, spec in specs], config)


class MergeTest(unittest.TestCase):
    """A connector generated from several specs of one API (`specs:`)."""

    @staticmethod
    def schemas(error_description: str) -> dict:
        return {
            "Reply": {"type": "object", "properties": {"holder": {"$ref": "#/components/schemas/Holder"},
                                                       "shared": {"$ref": "#/components/schemas/Shared"}}},
            "Holder": {"type": "object", "properties": {"error": {"$ref": "#/components/schemas/Error"}}},
            "Shared": {"type": "object", "properties": {"id": {"type": "string"}}},
            "Error": {"type": "object", "description": error_description,
                      "properties": {"code": {"type": "string"}}},
        }

    def test_a_schema_the_specs_define_differently_gets_the_spec_name(self):
        merged = merge(("Track", "track", merge_spec("/track", "track", self.schemas("Tracking's"))),
                       ("Ship", "ship", merge_spec("/ship", "ship", self.schemas("Shipping's"))))
        schemas = merged["components"]["schemas"]
        # `Error` differs; `Holder` and `Reply` only through what they refer to;
        # `Shared` is the same in both and kept once.
        self.assertEqual(sorted(schemas), ["Shared", "ShipError", "ShipHolder", "ShipReply",
                                           "TrackError", "TrackHolder", "TrackReply"])
        self.assertEqual(schemas["TrackHolder"]["properties"]["error"], {"$ref": "#/components/schemas/TrackError"})
        self.assertEqual(schemas["ShipReply"]["properties"]["shared"], {"$ref": "#/components/schemas/Shared"})
        response = operation(merged, "ship")["responses"]["200"]["content"]["application/json"]["schema"]
        self.assertEqual(response, {"$ref": "#/components/schemas/ShipReply"})
        self.assertEqual(sorted(merged["paths"]), ["/ship", "/track"])

    def test_one_name_spelled_two_ways_is_renamed(self):
        reply = {"type": "object", "properties": {"id": {"type": "string"}}}
        merged = merge(("Track", "track", merge_spec("/track", "track", {"Reply": reply})),
                       ("Ship", "ship", merge_spec("/ship", "ship", {"reply": reply}, root="reply")))
        self.assertEqual(sorted(merged["components"]["schemas"]), ["ShipReply", "TrackReply"])

    def test_first_operation_is_the_first_of_the_first_spec(self):
        merged = merge(("Track", "track", merge_spec("/track", "track", self.schemas("e"))),
                       ("Ship", "ship", merge_spec("/ship", "ship", self.schemas("e"))))
        self.assertTrue(operation(merged, "track")["x-runtara-first"])
        self.assertNotIn("x-runtara-first", operation(merged, "ship"))

    def test_a_listed_name_needs_to_match_in_one_spec_only(self):
        def specs():
            trans_id = {"in": "header", "name": "transId", "schema": {"type": "string"}}
            return (("Track", "track", merge_spec("/track", "track", self.schemas("e"), parameters=[trans_id])),
                    ("Ship", "ship", merge_spec("/ship", "ship", self.schemas("e"))))

        merged = merge(*specs(), connection_headers=["transId"])
        self.assertEqual(operation(merged, "track")["parameters"], [])
        with self.assertRaises(SystemExit) as raised:
            merge(*specs(), connection_headers=["transId", "transactionSrc"])
        self.assertIn("['transactionSrc']", str(raised.exception))

    def test_optional_fields_drop_what_the_spec_wrongly_requires(self):
        reply = {"type": "object", "required": ["id", "code", "name"],
                 "properties": {"id": {"type": "string"}, "code": {"type": "string"}, "name": {"type": "string"}}}
        specs = (("Track", "track", merge_spec("/track", "track", {"Reply": reply})),)
        merged = merge(*specs, optional_fields={"Reply": ["code", "name"]})
        self.assertEqual(merged["components"]["schemas"]["Reply"]["required"], ["id"])
        with self.assertRaises(SystemExit) as raised:
            merge(("Track", "track", merge_spec("/track", "track", {"Reply": reply})), optional_fields={"Reply": ["note"]})
        self.assertIn("['note']", str(raised.exception))

    def test_optional_fields_name_an_operations_own_request_body(self):
        # Medusa's spec writes a new customer's body in its operation and
        # requires every field of it.
        reply = {"type": "object", "properties": {"id": {"type": "string"}}}

        def spec():
            created = merge_spec("/customers", "PostCustomers", {"Reply": reply})
            operation = created["paths"]["/customers"].pop("get")
            operation["requestBody"] = {"content": {"application/json": {"schema": {
                "type": "object", "required": ["email", "first_name", "phone"],
                "properties": {name: {"type": "string"} for name in ("email", "first_name", "phone")}}}}}
            created["paths"]["/customers"]["post"] = operation
            return (("Customers", "PostCustomers", created),)

        merged = merge(*spec(), optional_fields={"PostCustomers": ["first_name", "phone"]},
                       operation_names={"PostCustomers": "createCustomer"})
        body = merged["paths"]["/customers"]["post"]["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(body["required"], ["email"])
        self.assertEqual(merged["paths"]["/customers"]["post"]["operationId"], "createCustomer")
        with self.assertRaises(SystemExit) as raised:
            merge(*spec(), optional_fields={"GetCustomers": ["phone"]})
        self.assertIn("`GetCustomers`", str(raised.exception))

    @staticmethod
    def based(path: str, op_id: str, base: str, *more_servers) -> dict:
        """A spec served, like eBay's, from `https://api.example.com{basePath}`."""
        spec = merge_spec(path, op_id, MergeTest.schemas("e"))
        spec["servers"] = [{"url": "https://api.example.com{basePath}",
                            "variables": {"basePath": {"default": base}}}, *more_servers]
        return spec

    def test_base_paths_on_one_host_move_into_the_paths(self):
        merged = merge(("Orders", "orders", self.based("/order/{id}", "orders", "/sell/fulfillment/v1",
                                                       {"url": "https://apiz.example.com/sell/fulfillment/v1"})),
                       ("Items", "items", self.based("/inventory_item", "items", "/sell/inventory/v1/")),
                       ("Root", "root", merge_spec("/privilege", "root", self.schemas("e"),
                                                   servers=("https://api.example.com",))))
        self.assertEqual(merged["servers"], [{"url": "https://api.example.com"}])
        self.assertEqual(sorted(merged["paths"]), ["/privilege", "/sell/fulfillment/v1/order/{id}",
                                                   "/sell/inventory/v1/inventory_item"])

    def test_servers_that_name_no_host_and_path_are_refused(self):
        for server in ({"url": "/api"}, {"url": "https://api.example.com/{version}", "variables": {"version": {}}}):
            unhosted = merge_spec("/ship", "ship", self.schemas("e"))
            unhosted["servers"] = [server]
            with self.subTest(server), self.assertRaises(SystemExit) as raised:
                merge(("Track", "track", merge_spec("/track", "track", self.schemas("e"))), ("Ship", "ship", unhosted))
            self.assertIn("`Ship`'s first one is no URL of a host and a path", str(raised.exception))

    def test_refusals(self):
        track = ("Track", "track", merge_spec("/track", "track", self.schemas("e")))
        cases = (
            ((track, ("Ship", "ship", merge_spec("/ship", "ship", self.schemas("e"),
                                                 servers=("https://other.example.com",)))), "servers"),
            ((track, ("Ship", "ship", merge_spec("/track", "ship", self.schemas("e")))), "more than one spec"),
            ((track, ("", "ship", merge_spec("/ship", "ship", self.schemas("e")))), "`name`"),
            ((track, ("Track", "ship", merge_spec("/ship", "ship", self.schemas("e")))), "`name`"),
            # Both would prefix `TrackError`; renaming used to loop forever.
            ((track, ("track", "ship", merge_spec("/ship", "ship", self.schemas("other")))), "`name`"),
            ((track, ("__", "ship", merge_spec("/ship", "ship", self.schemas("other")))), "`name`"),
        )
        for specs, fragment in cases:
            with self.assertRaises(SystemExit) as raised:
                merge(*specs)
            self.assertIn(fragment, str(raised.exception))


class RefusalTest(unittest.TestCase):
    """Shapes the templates cannot express yet fail at fetch, not at runtime."""

    @staticmethod
    def spec_with(op: dict, schemas: dict = None) -> dict:
        op = {"operationId": "op", "responses": {"204": {"description": "ok"}}, **op}
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"},
                "paths": {"/x": {"post": op}}, "components": {"schemas": schemas or {}}}

    def assert_refused(self, spec: dict, fragment: str, operations=("op",), **kwargs):
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(spec, list(operations), **kwargs)
        self.assertIn(fragment, str(raised.exception))

    def test_multipart_and_binary_bodies_are_refused(self):
        for media in ("multipart/form-data", "application/octet-stream"):
            spec = self.spec_with({"requestBody": {"content": {media: {"schema": {"type": "object"}}}}})
            self.assert_refused(spec, "only JSON and application/x-www-form-urlencoded bodies")

    def test_form_urlencoded_body_is_kept_and_marked(self):
        spec = self.spec_with({"requestBody": {"content": {
            "application/x-www-form-urlencoded": {"schema": {
                "type": "object",
                "required": ["To"],
                "properties": {"To": {"type": "string"}, "Body": {"type": "string"}},
            }},
        }}})
        sliced = cg.slice_spec(spec, ["op"])
        body = operation(sliced, "op")["requestBody"]
        self.assertEqual(list(body["content"]), ["application/x-www-form-urlencoded"])
        self.assertTrue(body["x-runtara-form-body"])

    def test_json_alternative_is_kept_when_present(self):
        spec = self.spec_with({"requestBody": {"content": {
            "application/x-www-form-urlencoded": {"schema": {"type": "object"}},
            "application/json": {"schema": {"type": "object"}},
        }}})
        sliced = cg.slice_spec(spec, ["op"])
        body = operation(sliced, "op")["requestBody"]
        self.assertEqual(list(body["content"]), ["application/json"])
        self.assertNotIn("x-runtara-form-body", body)

    def test_array_query_parameter_of_objects(self):
        for items in ({"type": "object", "properties": {"id": {"type": "string"}}},
                      {"type": "object", "additionalProperties": {"type": "string"}},
                      {"type": "object", "additionalProperties": True},
                      {"type": "object", "oneOf": [{"type": "string"}]}):
            ids = {"in": "query", "name": "ids", "schema": {"type": "array", "items": items}}
            self.assert_refused(self.spec_with({"parameters": [ids]}), "array query parameter `ids` of objects")

    def test_object_query_parameter(self):
        spec = self.spec_with({"parameters": [{"in": "query", "name": "filter", "style": "deepObject",
                                               "schema": {"type": "object"}}]})
        self.assert_refused(spec, "deepObject")

    def test_deep_object_without_fields_or_with_object_fields(self):
        spec = self.spec_with({"parameters": [{"in": "query", "name": "filter", "style": "deepObject", "schema": {
            "type": "object", "properties": {"range": {"type": "object"}}}}]})
        self.assert_refused(spec, "`range`")

    def test_object_query_parameter_in_other_styles(self):
        fields = {"type": "object", "properties": {"status": {"type": "string"}}}
        for extra in ({"style": "form", "explode": False}, {"style": "spaceDelimited"}):
            spec = self.spec_with({"parameters": [{"in": "query", "name": "filter", "schema": fields, **extra}]})
            self.assert_refused(spec, "is not supported")

    def test_required_cookie_parameter(self):
        spec = self.spec_with({"parameters": [{"in": "cookie", "name": "sid", "required": True,
                                               "schema": {"type": "string"}}]})
        self.assert_refused(spec, "cookie")

    def test_schema_names_that_collide_with_generated_code(self):
        response = {"200": {"description": "ok", "content": {"application/json": {
            "schema": {"$ref": "#/components/schemas/Value"}}}}}
        spec = self.spec_with({"responses": response}, {"Value": {"type": "object"}})
        self.assert_refused(spec, "model_names")
        # ...unless connector.yaml renames it.
        cg.slice_spec(spec, ["op"], {"Value": "Amount"})

        response["200"]["content"]["application/json"]["schema"]["$ref"] = "#/components/schemas/OpInput"
        spec = self.spec_with({"responses": response}, {"OpInput": {"type": "object"}})
        self.assert_refused(spec, "OpInput")


class DescribeFieldsTest(unittest.TestCase):
    def test_labels_overrides_and_json_defaults(self):
        spec = {"paths": {"/x": {"get": {"parameters": [
            {"in": "query", "name": "sort_by", "schema": {"type": "string", "default": "id"}},
            {"in": "query", "name": "org_id", "schema": {"type": "integer"}},
            {"in": "query", "name": "limit", "required": True, "schema": {"type": "integer", "default": 50}},
        ]}}}}
        cg.describe_fields(spec, {"org_id": "Organization"})
        sort_by, org_id, limit = spec["paths"]["/x"]["get"]["parameters"]
        self.assertEqual(sort_by["x-runtara-label"], "Sort By")
        # `#[field(default = …)]` is parsed as JSON, so a string default is quoted.
        self.assertEqual(sort_by["x-runtara-default"], '"id"')
        self.assertEqual(org_id["x-runtara-label"], "Organization")
        # A required field gets no default: the metadata would call it optional.
        self.assertNotIn("x-runtara-default", limit)

    def test_a_bare_ref_field_is_labelled_through_all_of(self):
        # openapi-generator drops a label written beside a `$ref`.
        schema = {"type": "object", "properties": {
            "bot_id": {"$ref": "#/components/schemas/defs_bot_id", "description": "The bot."},
            "ok": {"$ref": "#/components/schemas/defs_ok"},
        }}
        cg.describe_fields(schema, {"ok": "OK"})
        self.assertEqual(schema["properties"]["bot_id"], {
            "allOf": [{"$ref": "#/components/schemas/defs_bot_id"}],
            "description": "The bot.", "x-runtara-label": "Bot ID"})
        self.assertEqual(schema["properties"]["ok"]["x-runtara-label"], "OK")

    def test_property_named_properties_is_a_field_not_a_map(self):
        sliced = cg.slice_spec(sample_spec(), ["listItems"])
        cg.describe_fields(sliced, {})
        prop = sliced["components"]["schemas"]["Item"]["properties"]["properties"]
        self.assertEqual(prop["x-runtara-label"], "Properties")
        self.assertEqual(prop["example"], {"color": "red"})
        self.assertEqual(prop["properties"]["color"]["x-runtara-label"], "Color")


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class RenderTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), sample_spec(), OPERATIONS)
            cls.text = cg.render(Path(tmp))

    def assert_returns(self, function: str, return_type: str):
        signature = next(
            line for line in self.text.splitlines()
            if line.startswith(f"pub async fn {function}(")
        )
        self.assertIn(f"-> Result<{return_type}, AgentError>", signature)

    def test_response_containers_are_kept(self):
        self.assert_returns("list_items", "Vec<Item>")
        self.assert_returns("count_tags", "HashMap<String, i64>")
        self.assert_returns("count_items", "i64")
        self.assert_returns("update_item", "Item")
        self.assert_returns("delete_item", "Value")

    def test_nullable_optional_body_field_keeps_explicit_null(self):
        self.assertIn("pub owner_id: Option<Option<i64>>,", self.text)
        self.assertIn('deserialize_with = "kit::nullable"', self.text)
        self.assertIn("pub name: String,", self.text)
        self.assertIn("pub note: Option<String>,", self.text)

    def test_enums_keep_their_wire_type(self):
        self.assertNotIn("enum ", self.text)
        self.assertIn("pub priority: Option<i64>,", self.text)
        self.assertIn("pub state: Option<String>,", self.text)
        self.assertIn("pub order: Option<String>,", self.text)
        self.assertIn("One of: open, closed.", self.text)

    def test_any_of_is_raw_json(self):
        self.assertIn("pub type ItemValue = Value;", self.text)

    def test_query_arrays_follow_explode(self):
        self.assertIn('.query_each_opt("ids", &self.ids)', self.text)
        self.assertIn('.query_opt("tags", &self.tags)', self.text)

    def test_required_parameter_with_default_stays_required(self):
        self.assertIn("pub limit: i64,", self.text)
        self.assertNotIn('default = r##"50"##', self.text)

    def test_multi_tag_operation_is_rendered_once(self):
        self.assertEqual(self.text.count("pub async fn list_items("), 1)

    def test_text_is_printed_as_written(self):
        self.assertIn('r##"Shown as "Name" & stored as is"##', self.text)
        self.assertIn('display_name = r##"Delete Item"##', self.text)
        self.assertNotIn("&amp;", self.text)
        self.assertNotIn('\\"', self.text)


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class EnvelopeRenderTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        ticket = {"type": "object", "properties": {
            "subject": {"type": "string"},
            "id": {"type": "integer", "readOnly": True},
        }}
        page = {"in": "query", "name": "page", "style": "deepObject", "schema": {
            "type": "object", "properties": {"size": {"type": "integer"}}}}
        spec = spec_with({
            "parameters": [page],
            **json_body({"type": "object", "properties": {"ticket": {"$ref": "#/components/schemas/Ticket"}}}),
        }, {"Ticket": ticket})
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), spec, ["op"], integration_id=["sample_oauth", "sample_token"],
                        body_envelopes=["ticket"])
            cls.text = cg.render(Path(tmp))

    def test_envelope_fields_are_inputs_wrapped_back_into_the_body(self):
        self.assertIn("pub subject: Option<String>,", self.text)
        self.assertNotIn("pub ticket:", self.text)
        self.assertIn('.field_opt("subject", &self.subject)', self.text)
        self.assertIn('.envelope("ticket")', self.text)
        self.assertNotIn('.field_opt("id"', self.text)

    def test_bracketed_parameter_keeps_its_wire_name(self):
        self.assertIn('rename = "page[size]"', self.text)
        self.assertIn("pub page_size: Option<i64>,", self.text)
        self.assertIn('.query_opt("page[size]", &self.page_size)', self.text)

    def test_several_integrations(self):
        self.assertIn('integration_ids: vec!["sample_oauth".to_string(), "sample_token".to_string()]', self.text)


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class ComposedBodyRenderTest(unittest.TestCase):
    @staticmethod
    def render(body: dict, schemas: dict) -> str:
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), spec_with(json_body(body), schemas), ["op"])
            return cg.render(Path(tmp))

    def test_all_of_fields_are_inputs_and_a_required_one_stays_required(self):
        base = {"type": "object", "properties": {"note": {"type": "string"}}}
        text = self.render({"allOf": [
            {"$ref": "#/components/schemas/Base"},
            {"required": ["to"], "properties": {"to": {"type": "string"}}},
        ]}, {"Base": base})
        self.assertIn("pub to: String,", text)
        self.assertIn("pub note: Option<String>,", text)
        self.assertIn('.field("to", &self.to)', text)
        self.assertIn('.field_opt("note", &self.note)', text)
        self.assertNotIn("pub body:", text)

    def test_one_of_fields_are_all_optional_inputs(self):
        rated = {"type": "object", "required": ["rate"], "properties": {"rate": {"type": "string"}}}
        instant = {"type": "object", "required": ["shipment"], "properties": {"shipment": {"type": "string"}}}
        text = self.render(
            {"oneOf": [{"$ref": "#/components/schemas/Rated"}, {"$ref": "#/components/schemas/Instant"}]},
            {"Rated": rated, "Instant": instant},
        )
        self.assertIn("pub rate: Option<String>,", text)
        self.assertIn("pub shipment: Option<String>,", text)
        self.assertNotIn("pub body:", text)

    def test_fields_of_shapes_beside_common_ones_are_inputs(self):
        email = {"required": ["email"], "properties": {"email": {"type": "string"}}}
        phone = {"required": ["phone"], "properties": {"phone": {"type": "string"}}}
        text = self.render({"allOf": [
            {"type": "object", "required": ["name"], "properties": {"name": {"type": "string"}},
             "oneOf": [email, phone]},
        ]}, {})
        self.assertIn("pub name: String,", text)
        self.assertIn("pub email: Option<String>,", text)
        self.assertIn("pub phone: Option<String>,", text)
        self.assertIn('.field("name", &self.name)', text)
        self.assertIn('.field_opt("email", &self.email)', text)
        self.assertIn('.field_opt("phone", &self.phone)', text)
        self.assertNotIn("pub body:", text)

    def test_shapes_that_cannot_be_flattened_leave_a_body_input(self):
        text = self.render({"type": "object", "properties": {"name": {"type": "string"}}, "oneOf": [
            {"properties": {"email": {"type": "string"}}}, {"type": "object"},
        ]}, {})
        self.assertIn("pub body: Option<serde_json::Value>,", text)
        self.assertNotIn("pub name:", text)

    def test_field_that_is_an_object_or_an_id_stays_raw_json(self):
        address = {"type": "object", "properties": {"city": {"type": "string"}}}
        text = self.render({"allOf": [
            {"type": "object", "required": ["address_to"], "properties": {"address_to": {"oneOf": [
                {"$ref": "#/components/schemas/Address"}, {"type": "string"},
            ]}}},
        ]}, {"Address": address})
        self.assertRegex(text, r"pub address_to: \w+,")
        self.assertRegex(text, r"pub type \w*AddressTo = Value;")


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class ScalarOrObjectRenderTest(unittest.TestCase):
    """A required parameter that is a scalar or an object: either form alone
    deserializes, so `{"page": 3}` is a valid step input."""

    def test_both_forms_are_optional_fields(self):
        page = {"in": "query", "name": "page", "required": True, "style": "deepObject", "schema": {"oneOf": [
            {"type": "integer"},
            {"type": "object", "required": ["size"], "properties": {"size": {"type": "integer"}}},
        ]}}
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), spec_with({"parameters": [page]}, method="get"), ["op"])
            text = cg.render(Path(tmp))
        self.assertIn("pub page: Option<i64>,", text)
        self.assertIn("pub page_size: Option<i64>,", text)
        self.assertIn('.query_opt("page", &self.page)', text)
        self.assertIn('.query_opt("page[size]", &self.page_size)', text)


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class ModelNameRenderTest(unittest.TestCase):
    """Rendered with the real generator: every model a field refers to exists
    under that name, however the schema name mixes capitals and underscores."""

    NAMES = ["EmailCCObject", "IPv4Address", "XYzABCd", "HTMLBody", "OAuthToken", "SLAPolicyV2",
             "getHTTPResponseCode", "V2Item", "deal_status", "Mixed_Case_Name", "APIKeyAbc", "ABCdef"]

    def test_references_match_struct_names(self):
        schemas = {name: {"type": "object", "properties": {"id": {"type": "string"}}} for name in self.NAMES}
        schemas["Holder"] = {"type": "object", "properties": {
            f"f{i}": {"$ref": f"#/components/schemas/{name}"} for i, name in enumerate(self.NAMES)}}
        spec = spec_with(ok_json({"$ref": "#/components/schemas/Holder"}), schemas, method="get")
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), spec, ["op"])
            text = cg.render(Path(tmp))
        structs = set(re.findall(r"pub struct (\w+)", text))
        referenced = re.findall(r"pub f\d+: Option<(\w+)>", text)
        self.assertEqual(len(referenced), len(self.NAMES))
        self.assertEqual([name for name in referenced if name not in structs], [])

    def test_a_ref_field_keeps_its_type_and_gets_its_label(self):
        targets = {
            "Bot": {"type": "object", "properties": {"id": {"type": "string"}}},
            "Ids": {"type": "array", "items": {"type": "string"}},
            "Counts": {"type": "object", "additionalProperties": {"type": "integer"}},
            "Either": {"anyOf": [{"type": "string"}, {"$ref": "#/components/schemas/Bot"}]},
            "channel_id": {"type": "string", "pattern": "^C[A-Z0-9]+$"},
        }
        holder = {"type": "object", "properties": {
            name.lower(): {"$ref": f"#/components/schemas/{name}"} for name in targets}}
        op = {**ok_json({"$ref": "#/components/schemas/Holder"}), **json_body(copy.deepcopy(holder))}
        spec = spec_with(op, {**targets, "Holder": holder})
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), spec, ["op"])
            text = cg.render(Path(tmp))
        for struct in ("Holder", "OpInput"):
            body = text[text.index(f"pub struct {struct} "):]
            body = body[:body.index("\n}\n")]
            fields = dict(re.findall(r'display_name = r##"([^"]*)"##.*?pub \w+: ([^\n]+),', body, re.S))
            self.assertEqual(fields, {
                "Bot": "Option<Bot>", "IDs": "Option<Vec<String>>", "Counts": "Option<HashMap<String, i64>>",
                "Either": "Option<Either>", "Channel ID": "Option<String>"}, struct)
        # No struct of its own for a wrapped field.
        self.assertEqual(sorted(set(re.findall(r"pub struct (\w+)", text))),
                         ["Bot", "Holder", "OpInput", "OpRequest"])

    def test_inline_object_named_by_its_title(self):
        # UPS's proof of delivery: an inline object titled `POD`; Slack's
        # "Conversation IM Channel object", whose nested objects are named after it.
        nested = {"type": "array", "items": {"type": "object", "properties": {"id": {"type": "string"}}}}
        holder = {"type": "object", "properties": {
            f"f{i}": {"type": "object", "title": name, "properties": {"id": {"type": "string"}, "shares": nested}}
            for i, name in enumerate(["POD", "HTMLBody", "Proof of Delivery", "Conversation IM Channel object"])}}
        spec = spec_with(ok_json({"$ref": "#/components/schemas/Holder"}), {"Holder": holder}, method="get")
        with tempfile.TemporaryDirectory() as tmp:
            sliced = write_crate(Path(tmp), spec, ["op"])
            text = cg.render(Path(tmp))
        fields = sliced["components"]["schemas"]["Holder"]["properties"]
        # A title with spaces stays the field's label, as the vendor wrote it.
        self.assertEqual(fields["f2"]["x-runtara-label"], "Proof of Delivery")
        self.assertEqual(fields["f3"]["x-runtara-label"], "Conversation IM Channel object")
        structs = set(re.findall(r"pub struct (\w+)", text))
        referenced = re.findall(r"pub (?:f\d+|shares): Option<(?:Vec<)?(\w+)>", text)
        self.assertEqual(len(referenced), 8)
        self.assertEqual([name for name in referenced if name not in structs], [])


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class MergeRenderTest(unittest.TestCase):
    """Rendered with the real generator: the renamed schemas of a merged slice
    are the structs its fields and capabilities refer to."""

    def test_renamed_schemas_are_the_generated_structs(self):
        specs = [("Track", "track", merge_spec("/track", "track", MergeTest.schemas("Tracking's"))),
                 ("Ship", "ship", merge_spec("/ship", "ship", MergeTest.schemas("Shipping's")))]
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            (crate / "connector.yaml").write_text(yaml.safe_dump({
                "agent": {"id": "sample", "name": "Sample", "description": "Sample.",
                          "integration_id": "sample_token", "error_prefix": "SAMPLE"},
                "specs": [{"name": name, "url": "unused", "sha256": "unused", "operations": [op_id]}
                          for name, op_id, _ in specs],
            }))
            cg.write_json(crate / "spec.slice.json", merge(*specs))
            self.assertEqual(cg.drift(crate), [])
            text = cg.render(crate)
        structs = set(re.findall(r"pub struct (\w+)", text))
        self.assertLessEqual({"TrackReply", "ShipReply", "TrackError", "ShipError", "Shared"}, structs)
        self.assertIn("pub error: Option<TrackError>,", text)
        self.assertIn("pub async fn ship(input: ShipInput) -> Result<ShipReply, AgentError>", text)

    def test_folded_base_paths_are_in_the_request_paths(self):
        specs = [("Orders", "orders", MergeTest.based("/order", "orders", "/sell/fulfillment/v1")),
                 ("Items", "items", MergeTest.based("/inventory_item", "items", "/sell/inventory/v1"))]
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            (crate / "connector.yaml").write_text(yaml.safe_dump({
                "agent": {"id": "sample", "name": "Sample", "description": "Sample.",
                          "integration_id": "sample_token", "error_prefix": "SAMPLE"},
                "specs": [{"name": name, "url": "unused", "sha256": "unused", "operations": [op_id]}
                          for name, op_id, _ in specs],
            }))
            cg.write_json(crate / "spec.slice.json", merge(*specs))
            text = cg.render(crate)
        self.assertIn('String::from("/sell/fulfillment/v1/order")', text)
        self.assertIn('String::from("/sell/inventory/v1/inventory_item")', text)


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class ArrayBodyRenderTest(unittest.TestCase):
    """An array body of models (PayPal's JSON Patch list) names its items as
    every other model reference does, not `models::Patch`."""

    def test_an_array_body_of_models_is_a_vec_of_the_struct(self):
        patch = {"type": "object", "properties": {"op": {"type": "string"}, "path": {"type": "string"},
                                                  "value": {}}}
        spec = {"openapi": "3.0.1", "info": {"title": "t", "version": "1"},
                "servers": [{"url": "https://api.example.com"}], "paths": {"/orders/{id}": {"patch": {
                    "operationId": "patchOrder",
                    "parameters": [{"in": "path", "name": "id", "required": True, "schema": {"type": "string"}}],
                    **json_body({"type": "array", "items": {"$ref": "#/components/schemas/Patch"}}),
                    "responses": {"204": {"description": "Patched"}}}}},
                "components": {"schemas": {"Patch": patch}}}
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            write_crate(crate, spec, ["patchOrder"])
            text = cg.render(crate)
        self.assertIn("pub body: Option<Vec<Patch>>,", text)
        self.assertNotIn("models::", text)


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class NullableModelRenderTest(unittest.TestCase):
    """A nullable field keeps an explicit null apart from an absent one inside
    a model too, as in BigCommerce's batch of variants, where `price: null`
    falls back to the product's price; in a 3.1 spec as in a 3.0 one."""

    @staticmethod
    def spec(version: str, nullable_number: dict) -> dict:
        variant = {"type": "object", "properties": {
            "id": {"type": "integer"},
            "price": nullable_number,
            "sku": {"type": "string"},
        }}
        return {"openapi": version, "info": {"title": "t", "version": "1"},
                "servers": [{"url": "https://api.example.com"}], "paths": {
                    "/variants": {"put": {
                        "operationId": "updateVariants",
                        **json_body({"type": "array", "items": {"$ref": "#/components/schemas/Variant"}}),
                        "responses": {"200": {"description": "Updated"}}}},
                    "/products/{id}": {"put": {
                        "operationId": "updateProduct",
                        "parameters": [{"in": "path", "name": "id", "required": True,
                                        "schema": {"type": "integer"}}],
                        **json_body({"type": "object", "properties": {"weight": nullable_number}}),
                        "responses": {"204": {"description": "Updated"}}}}},
                "components": {"schemas": {"Variant": variant}}}

    def rendered(self, version: str, nullable_number: dict) -> str:
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            write_crate(crate, self.spec(version, nullable_number), ["updateVariants", "updateProduct"])
            return cg.render(crate)

    def test_a_nullable_model_field_tells_null_from_absent(self):
        for version, nullable_number in (("3.0.1", {"type": "number", "nullable": True}),
                                         ("3.1.0", {"type": ["number", "null"]})):
            with self.subTest(version):
                text = self.rendered(version, nullable_number)
                self.assertIn("pub price: Option<Option<f64>>,", text)
                self.assertIn("pub weight: Option<Option<f64>>,", text)
                self.assertIn('deserialize_with = "kit::nullable"', text)
                self.assertIn("pub sku: Option<String>,", text)


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class DriftTest(unittest.TestCase):
    def test_operations_labels_and_fixtures_must_match_the_slice(self):
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            write_crate(crate, sample_spec(), ["countItems"])
            self.assertEqual(cg.drift(crate), [])

            config = yaml.safe_load((crate / "connector.yaml").read_text())
            config["operations"].append("listItems")
            config["labels"] = {"limit": "Page size"}
            (crate / "connector.yaml").write_text(yaml.safe_dump(config))
            (crate / "tests" / "fixtures").mkdir(parents=True)
            (crate / "tests" / "fixtures" / "countItems.json").write_text(json.dumps(3))
            problems = cg.drift(crate)
            self.assertEqual(len(problems), 3, problems)


def input_names_spec() -> dict:
    return {
        "openapi": "3.0.3",
        "info": {"title": "T", "version": "1"},
        "servers": [{"url": "https://api.example.com"}],
        "paths": {
            "/calls": {
                "get": {
                    "operationId": "listCalls",
                    "tags": ["calls"],
                    "parameters": [
                        {"name": "connection_id", "in": "query", "x-runtara-input-name": "call_id",
                         "schema": {"type": "string"}},
                        {"name": "status[]", "in": "query", "x-runtara-input-name": "statuses",
                         "schema": {"type": "array", "items": {"type": "string"}}},
                        {"name": "filter", "in": "query", "style": "deepObject",
                         "schema": {"type": "object", "additionalProperties": True}},
                    ],
                    "responses": {"200": {"description": "ok", "content": {"application/json": {"schema": {"type": "object"}}}}},
                },
                "post": {
                    "operationId": "addCall",
                    "tags": ["calls"],
                    "requestBody": {"content": {"application/json": {"schema": {
                        "type": "object",
                        "required": ["connection_id"],
                        "properties": {
                            "connection_id": {"type": "string", "x-runtara-input-name": "call_id"},
                            "note": {"type": "string"},
                        },
                    }}}},
                    "responses": {"204": {"description": "done"}},
                },
            },
        },
    }


class InputNameTest(unittest.TestCase):
    def slice(self, spec: dict) -> dict:
        return cg.slice_spec(spec, ["listCalls", "addCall"])

    def test_inputs_can_be_named_apart_from_the_wire(self):
        self.slice(input_names_spec())

    def test_an_input_the_platform_sets_is_refused(self):
        for parameter_name in ("connection_id", "_connection"):
            spec = input_names_spec()
            del spec["paths"]["/calls"]["get"]["parameters"][0]["x-runtara-input-name"]
            spec["paths"]["/calls"]["get"]["parameters"][0]["name"] = parameter_name
            with self.assertRaisesRegex(SystemExit, "platform sets"):
                self.slice(spec)
        spec = input_names_spec()
        del spec["paths"]["/calls"]["post"]["requestBody"]["content"]["application/json"]["schema"]["properties"]["connection_id"]["x-runtara-input-name"]
        with self.assertRaisesRegex(SystemExit, "platform sets"):
            self.slice(spec)

    def test_two_inputs_with_one_name_are_refused(self):
        spec = input_names_spec()
        spec["paths"]["/calls"]["get"]["parameters"][1]["x-runtara-input-name"] = "call_id"
        with self.assertRaisesRegex(SystemExit, "two inputs"):
            self.slice(spec)

    def test_a_read_only_body_field_is_no_input(self):
        # It is never sent, so it does not collide with the input of its name.
        spec = input_names_spec()
        properties = spec["paths"]["/calls"]["post"]["requestBody"]["content"]["application/json"]["schema"]["properties"]
        properties["call_id"] = {"type": "string", "readOnly": True}
        self.slice(spec)
        del properties["call_id"]["readOnly"]
        with self.assertRaisesRegex(SystemExit, "two inputs"):
            self.slice(spec)

    def test_an_input_name_must_be_plain(self):
        spec = input_names_spec()
        spec["paths"]["/calls"]["get"]["parameters"][1]["x-runtara-input-name"] = "status[]"
        with self.assertRaisesRegex(SystemExit, "not a plain name"):
            self.slice(spec)
        spec = input_names_spec()
        spec["paths"]["/calls"]["get"]["parameters"][1]["x-runtara-input-name"] = "type"
        with self.assertRaisesRegex(SystemExit, "not a plain name"):
            self.slice(spec)

    def test_the_label_follows_the_input_name(self):
        sliced = self.slice(input_names_spec())
        cg.describe_fields(sliced, {})
        parameter = sliced["paths"]["/calls"]["get"]["parameters"][0]
        self.assertEqual(parameter["x-runtara-label"], "Call ID")

    def test_input_names_option_renames_parameters_and_unwrapped_envelope_fields(self):
        spec = {
            "openapi": "3.1.0",
            "info": {"title": "Test", "version": "1"},
            "servers": [{"url": "https://api.example.com"}],
            "paths": {
                "/actions": {
                    "post": {
                        "operationId": "createAction",
                        "tags": ["actions"],
                        "parameters": [
                            {"name": "status[]", "in": "query", "schema": {"type": "array", "items": {"type": "string"}}},
                        ],
                        "requestBody": {"required": True, "content": {"application/json": {"schema": {
                            "$ref": "#/components/schemas/CreateActionEnvelope",
                        }}}},
                        "responses": {"200": {"description": "ok"}},
                    },
                },
            },
            "components": {
                "schemas": {
                    "CreateActionEnvelope": {
                        "type": "object",
                        "required": ["data"],
                        "properties": {"data": {"$ref": "#/components/schemas/CreateActionData"}},
                    },
                    "CreateActionData": {
                        "type": "object",
                        "required": ["action_key"],
                        "properties": {
                            "action_key": {"type": "string"},
                            "connection_id": {"type": ["string", "null"], "format": "uuid"},
                        },
                    },
                },
            },
        }
        sliced = cg.slice_spec(
            spec,
            ["createAction"],
            body_envelopes=["data"],
            input_names={"connection_id": "app_connection_id", "status[]": "statuses"},
        )
        cg.retype_inputs(sliced, {"connection_id": {"type": "string", "format": "uuid"}})
        cg.describe_fields(sliced, {})
        op = sliced["paths"]["/actions"]["post"]
        self.assertEqual(op["requestBody"]["x-runtara-body-envelope"], "data")
        param = op["parameters"][0]
        self.assertEqual(param["x-runtara-input-name"], "statuses")
        self.assertEqual(param["x-runtara-label"], "Statuses")
        prop = sliced["components"]["schemas"]["CreateActionData"]["properties"]["connection_id"]
        self.assertEqual(prop["x-runtara-input-name"], "app_connection_id")
        self.assertEqual(prop["x-runtara-label"], "App Connection ID")
        # Caller's spec was not mutated in place.
        self.assertNotIn("x-runtara-input-name", spec["components"]["schemas"]["CreateActionData"]["properties"]["connection_id"])

    def test_input_names_option_rejects_unused_and_invalid_entries(self):
        spec = input_names_spec()
        with self.assertRaisesRegex(SystemExit, "input_names .* are no input"):
            cg.slice_spec(spec, ["listCalls", "addCall"], input_names={"missing": "other"})
        with self.assertRaisesRegex(SystemExit, "not a plain name"):
            cg.slice_spec(spec, ["listCalls", "addCall"], input_names={"note": "type"})
        with self.assertRaisesRegex(SystemExit, "platform sets"):
            cg.slice_spec(spec, ["listCalls", "addCall"], input_names={"note": "connection_id"})
        with self.assertRaisesRegex(SystemExit, "input_names maps"):
            cg.slice_spec(spec, ["listCalls", "addCall"], input_names=["note"])

    def test_drift_catches_stale_input_names(self):
        spec = input_names_spec()
        del spec["paths"]["/calls"]["post"]["requestBody"]["content"]["application/json"]["schema"]["properties"]["connection_id"]["x-runtara-input-name"]
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            write_crate(crate, spec, ["addCall"], input_names={"connection_id": "app_connection_id"})
            self.assertEqual(cg.drift(crate), [])
            config = cg.load_config(crate)
            config["input_names"]["connection_id"] = "other_connection_id"
            (crate / "connector.yaml").write_text(cg.yaml.safe_dump(config))
            problems = cg.drift(crate)
            self.assertTrue(any("other_connection_id" in p for p in problems), problems)


class FreeFormQueryTest(unittest.TestCase):
    def parameter(self, **changes) -> dict:
        spec = input_names_spec()
        parameter = spec["paths"]["/calls"]["get"]["parameters"][2]
        parameter.update(changes)
        spec["paths"]["/calls"]["get"]["parameters"] = [parameter]
        return spec

    def test_it_is_kept_as_one_input(self):
        sliced = cg.slice_spec(self.parameter(), ["listCalls"])
        parameter = sliced["paths"]["/calls"]["get"]["parameters"][0]
        self.assertEqual(parameter["name"], "filter")
        self.assertIs(parameter[cg.FREE_FORM_QUERY], True)

    def test_an_object_that_declares_no_keys_or_values_is_still_refused(self):
        spec = self.parameter(schema={"type": "object"})
        with self.assertRaisesRegex(SystemExit, "without declared fields"):
            cg.slice_spec(spec, ["listCalls"])

    def test_another_style_is_still_refused(self):
        spec = self.parameter(style="form")
        with self.assertRaisesRegex(SystemExit, "without declared fields"):
            cg.slice_spec(spec, ["listCalls"])


class LocalSpecTest(unittest.TestCase):
    def test_a_path_is_read_from_the_crate_and_pinned(self):
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            (crate / "openapi.yaml").write_bytes(b"spec")
            digest = "c7a1d03c1b9d7a5f0b8e6d0a2b6c3b5e"
            with self.assertRaisesRegex(SystemExit, "openapi.yaml changed"):
                cg.download({"path": "openapi.yaml", "sha256": digest}, crate)
            actual = cg.hashlib.sha256(b"spec").hexdigest()
            self.assertEqual(cg.download({"path": "openapi.yaml", "sha256": actual}, crate), b"spec")

    def test_exactly_one_location_is_named(self):
        for source in ({"sha256": "x"}, {"url": "u", "path": "p", "sha256": "x"}):
            with self.assertRaisesRegex(SystemExit, "exactly one"):
                cg.download(source, Path("."))


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class InputNameRenderTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), input_names_spec(), ["listCalls", "addCall"])
            cls.text = cg.render(Path(tmp))

    def test_the_input_is_named_apart_from_what_is_sent(self):
        inputs = re.findall(r"pub struct \w+Input \{.*?\n\}", self.text, re.S)
        self.assertEqual(len(inputs), 2)
        for fields in inputs:
            self.assertIn('rename = "call_id"', fields)
            self.assertNotIn('rename = "connection_id"', fields)
        self.assertIn('.query_opt("connection_id", &self.call_id)', self.text)
        self.assertIn('.field("connection_id", &self.call_id)', self.text)

    def test_the_rust_field_takes_the_input_name(self):
        # The agent macro hides a field named `connection_id` from the metadata.
        inputs = re.findall(r"pub struct \w+Input \{.*?\n\}", self.text, re.S)
        for fields in inputs:
            self.assertRegex(fields, r"pub call_id: ")
            self.assertNotIn("pub connection_id:", fields)

    def test_an_array_keeps_its_wire_name(self):
        self.assertIn('rename = "statuses"', self.text)
        self.assertIn('"status[]"', self.text)

    def test_a_free_form_parameter_is_sent_key_by_key(self):
        self.assertIn('.query_object_opt("filter", &self.filter)', self.text)


class MergeComponentsTest(unittest.TestCase):
    """What the specs of one API may word differently (Zoho's, one per resource)."""

    def test_servers_that_differ_only_in_their_descriptions_merge(self):
        def spec(path, op_id, description):
            spec = merge_spec(path, op_id, {"Reply": {"type": "object"}})
            spec["servers"] = [{"url": "https://zohoapis.{dc}/crm/{version}", "description": description,
                                "variables": {"dc": {"default": "com", "description": description},
                                              "version": {"default": "v8"}}}]
            return spec

        merged = merge(("Records", "records", spec("/records", "records", "Records server")),
                       ("Users", "users", spec("/users", "users", "API Server URL")))
        self.assertEqual(merged["servers"][0]["url"], "https://zohoapis.{dc}/crm/{version}")
        # A variable naming the host still has to agree.
        other = spec("/users", "users", "x")
        other["servers"][0]["variables"]["dc"]["default"] = "eu"
        with self.assertRaises(SystemExit) as raised:
            merge(("Records", "records", spec("/records", "records", "y")), ("Users", "users", other))
        self.assertIn("different hosts (https://zohoapis.com, https://zohoapis.eu)", str(raised.exception))
        # A variable in the path may differ: each spec's requests keep the
        # path its own server names.
        older = spec("/users", "users", "x")
        older["servers"][0]["variables"]["version"]["default"] = "v7"
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            merged = merge(("Records", "records", spec("/records", "records", "y")), ("Users", "users", older))
        self.assertEqual(merged["servers"], [{"url": "https://zohoapis.com"}])
        self.assertEqual(sorted(merged["paths"]), ["/crm/v7/users", "/crm/v8/records"])
        self.assertIn("note: Users: its paths go under https://zohoapis.com/crm/v7", out.getvalue())

    def test_a_parameter_the_specs_define_differently_gets_the_spec_name(self):
        def spec(path, op_id, description):
            spec = merge_spec(path, op_id, {"Reply": {"type": "object"}},
                              parameters=[{"$ref": "#/components/parameters/Page"},
                                          {"$ref": "#/components/parameters/Fields"}])
            spec["components"]["parameters"] = {
                "Page": {"in": "query", "name": "page", "description": description,
                         "schema": {"type": "integer"}},
                "Fields": {"in": "query", "name": "fields", "schema": {"type": "string"}},
            }
            return spec

        merged = merge(("Records", "records", spec("/records", "records", "Records' page")),
                       ("Users", "users", spec("/users", "users", "Users' page")))
        # `Page` differs and is renamed per spec; `Fields` is the same and kept once.
        self.assertEqual(sorted(merged["components"]["parameters"]), ["Fields", "RecordsPage", "UsersPage"])
        refs = [p["$ref"] for p in operation(merged, "users")["parameters"]]
        self.assertEqual(refs, ["#/components/parameters/UsersPage", "#/components/parameters/Fields"])
        self.assertEqual(merged["components"]["parameters"]["RecordsPage"]["description"], "Records' page")


class OmitParametersTest(unittest.TestCase):
    """`omit_parameters`: query or header parameters no step input carries."""

    @staticmethod
    def spec() -> dict:
        filters = {"in": "query", "name": "filters", "schema": {"oneOf": [
            {"type": "object", "properties": {"field": {"type": "string"}}},
            {"type": "object", "properties": {"group": {"type": "array", "items": {"type": "object"}}}},
        ]}}
        page = {"in": "query", "name": "page", "schema": {"type": "integer"}}
        return spec_with({"parameters": [filters, page]}, method="get")

    def test_an_omitted_parameter_is_no_input_and_is_not_checked(self):
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(self.spec(), ["op"])
        self.assertIn("non-scalar alternatives", str(raised.exception))
        sliced = cg.slice_spec(self.spec(), ["op"], omit_parameters=["filters"])
        self.assertEqual([p["name"] for p in operation(sliced, "op")["parameters"]], ["page"])

    def test_an_unmatched_name_fails(self):
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(self.spec(), ["op"], omit_parameters=["filters", "sort"])
        self.assertIn("['sort']", str(raised.exception))


class ReadOperationsTest(unittest.TestCase):
    """`read_operations`: an operation that only reads though its method is not GET."""

    @staticmethod
    def spec() -> dict:
        ok = {"responses": {"200": {"description": "ok"}}}
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            "/coql": {"post": {"operationId": "query", **ok}},
            "/records": {"post": {"operationId": "create", **ok}},
        }}

    def test_a_listed_operation_has_no_side_effects(self):
        sliced = cg.slice_spec(self.spec(), ["query", "create"], read_operations=["query"])
        self.assertNotIn("x-runtara-side-effects", operation(sliced, "query"))
        self.assertTrue(operation(sliced, "create")["x-runtara-side-effects"])

    def test_an_unmatched_name_fails(self):
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(self.spec(), ["query"], read_operations=["search"])
        self.assertIn("['search']", str(raised.exception))


class QueryObjectsTest(unittest.TestCase):
    """`query_objects`: one object a vendor declares as one query parameter per
    key at fixed indices (Magento's `searchCriteria[filterGroups][0]…`)."""

    DESCRIPTION = "Magento's search criteria."

    @staticmethod
    def spec() -> dict:
        def query(name, type_="string", **extra):
            return {"in": "query", "name": name, "schema": {"type": type_}, **extra}

        return spec_with({"parameters": [
            query("searchCriteria[filterGroups][0][filters][0][field]", description="Field"),
            query("searchCriteria[filterGroups][0][filters][0][value]"),
            query("fields"),
            query("searchCriteria[pageSize]", "integer"),
        ]}, method="get")

    def test_the_bracketed_parameters_become_one_free_form_object(self):
        sliced = cg.slice_spec(self.spec(), ["op"], query_objects={"searchCriteria": self.DESCRIPTION})
        parameters = operation(sliced, "op")["parameters"]
        self.assertEqual([p["name"] for p in parameters], ["searchCriteria", "fields"])
        self.assertEqual(parameters[0], {
            "name": "searchCriteria", "in": "query", "description": self.DESCRIPTION,
            "style": "deepObject", "explode": True,
            "schema": {"type": "object", "additionalProperties": True},
            cg.FREE_FORM_QUERY: True,
        })

    def test_a_required_key_makes_the_object_required(self):
        spec = self.spec()
        spec["paths"]["/x"]["get"]["parameters"][3]["required"] = True
        sliced = cg.slice_spec(spec, ["op"], query_objects={"searchCriteria": self.DESCRIPTION})
        self.assertTrue(operation(sliced, "op")["parameters"][0]["required"])

    def test_the_connector_can_require_an_object_the_spec_leaves_optional(self):
        optional = cg.slice_spec(self.spec(), ["op"], query_objects={"searchCriteria": self.DESCRIPTION})
        self.assertNotIn("required", operation(optional, "op")["parameters"][0])
        required = cg.slice_spec(self.spec(), ["op"], query_objects={
            "searchCriteria": {"description": self.DESCRIPTION, "required": True}})
        parameter = operation(required, "op")["parameters"][0]
        self.assertTrue(parameter["required"])
        self.assertEqual(parameter["description"], self.DESCRIPTION)

    def test_an_object_no_parameter_starts_fails(self):
        with self.assertRaises(SystemExit) as raised:
            cg.slice_spec(self.spec(), ["op"], query_objects={"searchCriteria": "d", "filter": "d"})
        self.assertIn("['filter'] start no query parameter", str(raised.exception))

    def test_each_object_needs_a_description(self):
        for value in ("", {"required": True}, {"description": "d", "required": "yes"}, {"description": "d", "x": 1}):
            with self.subTest(value=value), self.assertRaises(SystemExit) as raised:
                cg.slice_spec(self.spec(), ["op"], query_objects={"searchCriteria": value})
            self.assertIn("description", str(raised.exception))


class NoSuccessResponseTest(unittest.TestCase):
    """An operation that declares no 2xx response (Magento's save of source
    items: only 400, 401 and `default`) answers with no declared body, not
    with its error's shape."""

    def test_it_gets_a_200_without_a_body(self):
        error = {"description": "error", "content": {"application/json": {
            "schema": {"$ref": "#/components/schemas/Error"}}}}
        spec = spec_with({"responses": {"400": error, "default": error}},
                         {"Error": {"type": "object", "properties": {"message": {"type": "string"}}}})
        printed = io.StringIO()
        with contextlib.redirect_stdout(printed):
            responses = operation(cg.slice_spec(spec, ["op"]), "op")["responses"]
        self.assertEqual(responses["200"], {"description": "OK"})
        self.assertEqual(set(responses), {"200", "400", "default"})
        # Said, so that a spec whose success is its `default` is noticed.
        self.assertIn("note: op: declares no 2xx response", printed.getvalue())

    def test_a_declared_success_is_left_alone(self):
        responses = operation(cg.slice_spec(spec_with({}), ["op"]), "op")["responses"]
        self.assertEqual(set(responses), {"204"})


class OperationNamesTest(unittest.TestCase):
    """`operation_names`: the name an operation is generated under, for a
    vendor whose operationIds are derived from paths (Magento's
    `GetV1OrdersId`)."""

    @staticmethod
    def spec() -> dict:
        ok = {"responses": {"200": {"description": "ok"}}}
        return {"openapi": "3.0.1", "info": {"title": "t", "version": "1"}, "paths": {
            "/V1/orders/{id}": {"get": {"operationId": "GetV1OrdersId", **ok}},
            "/V1/orders": {"get": {"operationId": "GetV1Orders", "summary": "Lists orders.", **ok}},
        }}

    def sliced(self, names: dict) -> dict:
        return cg.slice_specs([({"operations": ["GetV1OrdersId", "GetV1Orders"]}, self.spec())],
                              {"operation_names": names})

    def test_a_renamed_operation_takes_its_label_from_the_new_name(self):
        sliced = self.sliced({"GetV1OrdersId": "getOrder", "GetV1Orders": "searchOrders"})
        self.assertEqual(operation(sliced, "getOrder")["x-runtara-summary"], "Get Order")
        # The vendor's own summary stays the label.
        self.assertEqual(operation(sliced, "searchOrders")["x-runtara-summary"], "Lists orders.")

    def test_unlisted_bad_and_clashing_names_fail(self):
        for names, message in [
            ({"GetV1Invoices": "getInvoice"}, "['GetV1Invoices'] are not in operations"),
            ({"GetV1OrdersId": "get_order"}, "not camelCase"),
            ({"GetV1OrdersId": "GetV1Orders"}, "not camelCase"),
            ({"GetV1OrdersId": "orders", "GetV1Orders": "orders"}, "['orders'] would name two operations"),
        ]:
            with self.subTest(names=names), self.assertRaises(SystemExit) as raised:
                self.sliced(names)
            self.assertIn(message, str(raised.exception))

    def test_an_entry_may_also_describe_the_operation(self):
        sliced = self.sliced({"GetV1OrdersId": {"name": "getOrder", "description": " Reads one order. "},
                              "GetV1Orders": {"name": "searchOrders"}})
        order = operation(sliced, "getOrder")
        self.assertEqual((order["x-runtara-summary"], order["description"]), ("Get Order", "Reads one order."))
        self.assertNotIn("description", operation(sliced, "searchOrders"))
        for entry in ({"name": "getOrder", "summary": "x"}, {"name": "getOrder", "description": ""}):
            with self.subTest(entry=entry), self.assertRaises(SystemExit) as raised:
                self.sliced({"GetV1OrdersId": entry})
            self.assertIn("takes a name", str(raised.exception))

    def test_an_entry_may_label_the_operation_over_the_vendors_summary(self):
        sliced = self.sliced({"GetV1Orders": {"name": "searchOrders", "label": " Search Orders "}})
        self.assertEqual(operation(sliced, "searchOrders")["x-runtara-summary"], "Search Orders")
        with self.assertRaises(SystemExit) as raised:
            self.sliced({"GetV1Orders": {"name": "searchOrders", "label": " "}})
        self.assertIn("takes a name", str(raised.exception))

    def test_check_reads_the_listed_operations_under_their_new_names(self):
        names = {"GetV1OrdersId": {"name": "getOrder", "description": "Reads one order."}}
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            (crate / "connector.yaml").write_text(yaml.safe_dump({
                "spec": {"path": "unused", "sha256": "unused"},
                "operations": ["GetV1OrdersId", "GetV1Orders"], "operation_names": names}))
            cg.write_json(crate / "spec.slice.json", self.sliced(names))
            self.assertEqual(cg.drift(crate), [])


def records_spec(openapi: str = "3.0.1") -> dict:
    """An API of records that refer to one another, as Shopware's do: an order
    has a currency and deliveries, a delivery has its order, and a price is a
    value with no `id`. The update takes the order's `id` in its path and in its
    body; the create takes it in the body only."""
    ref = {"$ref": "#/components/schemas/Order"}
    ok = {"200": {"description": "ok", "content": {"application/json": {"schema": {
        "type": "object", "properties": {"data": ref}}}}}}
    body = {"content": {"application/json": {"schema": ref}}}
    path_id = {"name": "id", "in": "path", "required": True, "schema": {"type": "string"}}
    return {"openapi": openapi, "info": {"title": "t", "version": "1"}, "paths": {
        "/order": {"post": {"operationId": "createOrder", "requestBody": body, "responses": ok}},
        "/order/{id}": {"patch": {"operationId": "updateOrder", "parameters": [path_id],
                                  "requestBody": body, "responses": ok}},
    }, "components": {"schemas": {
        "Order": {"type": "object", "required": ["id", "number"], "properties": {
            "id": {"type": "string"},
            "number": {"type": "string"},
            "currency": {"$ref": "#/components/schemas/Currency", "description": "The order's currency"},
            "billing": {"allOf": [{"$ref": "#/components/schemas/Address"}], "description": "Billed to"},
            "deliveries": {"type": "array", "items": {"$ref": "#/components/schemas/Delivery"}},
            "byChannel": {"type": "object", "additionalProperties": {"$ref": "#/components/schemas/Delivery"}},
            "replacedBy": {"anyOf": [ref, {"type": "null"}], "description": "The order replacing it"},
            "source": {"oneOf": [{"$ref": "#/components/schemas/Currency"},
                                 {"$ref": "#/components/schemas/Address"}]},
            "prices": {"type": "array", "items": {"$ref": "#/components/schemas/Price"}},
        }},
        "Currency": {"type": "object", "properties": {"id": {"type": "string"}, "iso": {"type": "string"}}},
        "Address": {"type": "object", "properties": {"id": {"type": "string"}, "city": {"type": "string"}}},
        "Delivery": {"type": "object", "properties": {"id": {"type": "string"}, "order": ref}},
        "Price": {"type": "object", "properties": {"gross": {"type": "number", "format": "float"},
                                                   "currency": {"$ref": "#/components/schemas/Currency"}}},
    }}}


def slice_records(spec: dict, **config) -> dict:
    return cg.slice_specs([({"operations": ["createOrder", "updateOrder"]}, spec)], config)


class OpaqueRecordsTest(unittest.TestCase):
    """`opaque_records`: what one record refers to of another is any JSON."""

    def test_references_to_records_are_any_json_and_values_stay_typed(self):
        sliced = slice_records(records_spec(), opaque_records=True, path_parameters_win=True)
        schemas = sliced["components"]["schemas"]
        order = schemas["Order"]["properties"]
        self.assertEqual(order["currency"], {"description": "The order's currency"})
        self.assertEqual(order["billing"], {"description": "Billed to"})
        self.assertEqual(order["deliveries"], {"type": "array", "items": {}})
        self.assertEqual(order["byChannel"], {"type": "object", "additionalProperties": {}})
        # 3.1's nullable reference stays nullable.
        self.assertEqual(order["replacedBy"], {"description": "The order replacing it", "nullable": True})
        # One of several records is one of several shapes, as it was.
        self.assertEqual(len(order["source"]["oneOf"]), 2)
        # A price has no id of its own: it stays a type, and what it refers to
        # is any JSON too.
        self.assertEqual(order["prices"]["items"], {"$ref": "#/components/schemas/Price"})
        self.assertEqual(schemas["Price"]["properties"]["currency"], {})
        # Only what is still referred to is sliced: the records a one-of names,
        # but no delivery.
        self.assertEqual(sorted(schemas), ["Address", "Currency", "Order", "Price", "UpdateOrderBody"])
        # What an operation refers to itself stays typed.
        response = operation(sliced, "createOrder")["responses"]["200"]["content"]["application/json"]
        self.assertEqual(response["schema"]["properties"]["data"], {"$ref": "#/components/schemas/Order"})

    def test_without_the_option_records_stay_typed(self):
        sliced = slice_records(records_spec(), path_parameters_win=True)
        self.assertIn("Delivery", sliced["components"]["schemas"])

    def test_a_flag_that_changes_nothing_or_is_no_boolean_fails(self):
        spec = records_spec()
        for schema in spec["components"]["schemas"].values():
            schema["properties"].pop("id", None)
        with self.assertRaises(SystemExit) as raised:
            cg.slice_specs([({"operations": ["createOrder"]}, spec)], {"opaque_records": True})
        self.assertIn("opaque_records is true, but no schema", str(raised.exception))
        with self.assertRaises(SystemExit) as raised:
            slice_records(records_spec(), opaque_records="yes")
        self.assertIn("true or false", str(raised.exception))


class PathParametersWinTest(unittest.TestCase):
    """`path_parameters_win`: a body field named like a path parameter is left
    out, and the path's is the input."""

    def test_the_update_gets_a_body_of_its_own_without_the_field(self):
        sliced = slice_records(records_spec(), path_parameters_win=True)
        schemas = sliced["components"]["schemas"]
        update = operation(sliced, "updateOrder")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(update, {"$ref": "#/components/schemas/UpdateOrderBody"})
        self.assertNotIn("id", schemas["UpdateOrderBody"]["properties"])
        self.assertEqual(schemas["UpdateOrderBody"]["required"], ["number"])
        # The create's body is the record's, `id` and all.
        create = operation(sliced, "createOrder")["requestBody"]["content"]["application/json"]["schema"]
        self.assertEqual(create, {"$ref": "#/components/schemas/Order"})
        self.assertIn("id", schemas["Order"]["properties"])

    def test_without_the_option_the_two_inputs_clash(self):
        with self.assertRaises(SystemExit) as raised:
            slice_records(records_spec())
        self.assertIn("updateOrder: two inputs are named `id`", str(raised.exception))

    def test_a_path_parameter_with_an_input_name_of_its_own_clashes_with_nothing(self):
        spec = records_spec()
        spec["paths"]["/order/{id}"]["patch"]["parameters"][0][cg.INPUT_NAME] = "order_id"
        with self.assertRaises(SystemExit) as raised:
            slice_records(spec, path_parameters_win=True)
        self.assertIn("no listed operation's request body repeats", str(raised.exception))

    def test_a_body_name_the_spec_has_already_fails(self):
        spec = records_spec()
        spec["components"]["schemas"]["UpdateOrderBody"] = {"type": "object"}
        with self.assertRaises(SystemExit) as raised:
            slice_records(spec, path_parameters_win=True)
        self.assertIn("`UpdateOrderBody`, which is a schema of the spec's already", str(raised.exception))


class OpenApi32Test(unittest.TestCase):
    """A 3.2 spec is sliced as it is, and refused only where the slice uses what
    3.2 added."""

    def test_a_32_spec_that_uses_nothing_new_is_sliced(self):
        spec = records_spec("3.2.0")
        spec["$self"] = "https://example.com/openapi.json"
        spec["tags"] = [{"name": "orders", "parent": "commerce", "kind": "nav"}]
        sliced = slice_records(spec, path_parameters_win=True)
        self.assertEqual(sliced["openapi"], "3.2.0")
        self.assertNotIn("$self", sliced)

    def test_what_32_added_in_the_slice_is_refused(self):
        streamed = records_spec("3.2.0")
        streamed["paths"]["/order"]["post"]["responses"]["200"]["content"] = {
            "text/event-stream": {"itemSchema": {"type": "object"}}}
        querystring = records_spec("3.2.0")
        querystring["paths"]["/order"]["post"]["parameters"] = [
            {"name": "q", "in": "querystring", "content": {"application/json": {"schema": {}}}}]
        for spec, feature in ((streamed, "itemSchema"), (querystring, "in: querystring")):
            with self.subTest(feature=feature), self.assertRaises(SystemExit) as raised:
                slice_records(spec, path_parameters_win=True)
            self.assertIn(feature, str(raised.exception))

    def test_other_versions_are_refused(self):
        with self.assertRaises(SystemExit) as raised:
            slice_records(records_spec("4.0.0"), path_parameters_win=True)
        self.assertIn("OpenAPI 4.0.0 is not supported", str(raised.exception))


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class RecordsRenderTest(unittest.TestCase):
    """A 3.2 spec of records renders: references to records are `Value`, and
    the update takes its `id` from the path only."""

    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            (crate / "connector.yaml").write_text(yaml.safe_dump({
                "agent": {"id": "sample", "name": "Sample", "description": "Sample.",
                          "integration_id": "sample_token", "error_prefix": "SAMPLE"},
                "spec": {"url": "unused", "sha256": "unused"},
                "operations": ["createOrder", "updateOrder"],
                "opaque_records": True, "path_parameters_win": True,
            }))
            sliced = slice_records(records_spec("3.2.0"), opaque_records=True, path_parameters_win=True)
            cg.describe_fields(sliced, {})
            cg.write_json(crate / "spec.slice.json", sliced)
            cls.text = cg.render(crate)
            cls.flat = re.sub(r"\s+", " ", cls.text)

    def section(self, start: str, end: str) -> str:
        return self.flat[self.flat.index(start):][:self.flat[self.flat.index(start):].index(end)]

    def test_references_to_records_are_raw_json(self):
        # Any JSON may be null: a step can clear what a record refers to.
        self.assertIn("pub currency: Option<Option<Value>>,", self.text)
        self.assertIn("pub replaced_by: Option<Option<Value>>,", self.text)
        self.assertIn("pub deliveries: Option<Vec<Value>>,", self.text)
        self.assertIn("pub by_channel: Option<HashMap<String, Value>>,", self.text)
        self.assertIn("pub prices: Option<Vec<Price>>,", self.text)
        self.assertNotIn("pub struct Delivery", self.text)

    def test_a_float_is_read_as_a_double(self):
        # As an f32, Shopware's amount 2396.8 would be 2396.800048828125.
        self.assertIn("pub gross: Option<f64>,", self.text)
        self.assertNotIn("f32", self.text)

    def test_the_update_takes_the_id_from_its_path_only(self):
        update = self.section("pub struct UpdateOrderInput", "} #[capability(")
        self.assertEqual(update.count("pub id: String,"), 1)
        request = self.section("impl UpdateOrderInput", "} }")
        self.assertIn('format!("/order/{id}", id = kit::encode_path(&self.id))', request)
        self.assertNotIn('"id"', request)
        create = self.section("impl CreateOrderInput", "} }")
        self.assertIn('.field("id", &self.id)', create)


class PropertyNameTest(unittest.TestCase):
    def test_runs_of_underscores_collapse_and_other_names_are_left_to_the_generator(self):
        sliced = {"components": {"schemas": {"Lead": {"type": "object", "properties": {
            "status_reason__s": {"type": "string"},
            "Owner__C": {"type": "string"},
            "Last_Name": {"type": "string"},
            "$approval": {"type": "object"},
            "_id": {"type": "string"},
        }}}}}
        self.assertEqual(cg.property_name_mappings(sliced),
                         {"Owner__C": "owner_c", "status_reason__s": "status_reason_s"})

    def test_parameters_get_the_same_treatment(self):
        def parameter(name):
            return {"in": "query", "name": name, "schema": {"type": "string"}}

        sliced = {"paths": {"/users": {"get": {"parameters": [
            parameter("type__s"), parameter("page[size]"), parameter("per_page"), parameter("_id")]}}}}
        self.assertEqual(cg.parameter_name_mappings(sliced),
                         {"page[size]": "page_size", "type__s": "type_s"})


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class ModelNamesRenderTest(unittest.TestCase):
    """A schema renamed with `model_names` (one that would clash with the
    generated code) is generated under its new name, and used by it."""

    def test_the_struct_and_its_uses_take_the_new_name(self):
        schemas = {
            "Value": {"type": "object", "properties": {"amount": {"type": "number"}}},
            "Holder": {"type": "object", "properties": {"value": {"$ref": "#/components/schemas/Value"}}},
        }
        spec = spec_with(ok_json({"$ref": "#/components/schemas/Holder"}), schemas, method="get")
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), spec, ["op"], model_names={"Value": "Amount"})
            text = cg.render(Path(tmp))
        self.assertIn("pub struct Amount {", text)
        self.assertIn("pub value: Option<Amount>,", text)
        self.assertNotIn("pub struct Value", text)
        registry = re.sub(r"\s+", " ", text[text.index("let output_types"):])
        self.assertIn('"Amount", &__OUTPUT_META_Amount as &OutputTypeMeta', registry)


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class InlineNameRenderTest(unittest.TestCase):
    """An inline schema takes its name from the operation, acronyms included
    (Zoho's `executeCOQLQuery`): its struct and every use of it agree."""

    def test_inline_models_of_an_acronym_operation_match_their_uses(self):
        response = {"type": "object", "properties": {
            "data": {"type": "array", "items": {"type": "object", "additionalProperties": True}},
            "info": {"type": "object", "properties": {"count": {"type": "integer"}}},
            "status_reason__s": {"type": "string"},
        }}
        op = {"operationId": "executeCOQLQuery", **ok_json(response)}
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), spec_with(op), ["executeCOQLQuery"])
            text = cg.render(Path(tmp))
        structs = set(re.findall(r"pub struct (\w+)", text))
        returned = re.search(r"-> Result<(\w+), AgentError>", text).group(1)
        info = re.search(r"pub info: Option<(\w+)>", text).group(1)
        self.assertIn(returned, structs)
        self.assertIn(info, structs)
        registry = re.sub(r"\s+", " ", text[text.index("let output_types"):])
        self.assertIn(f'"{returned}", &__OUTPUT_META_{returned} as &OutputTypeMeta', registry)
        self.assertIn('rename = "status_reason__s"', text)
        self.assertIn("pub status_reason_s: Option<String>,", text)


# ---------------------------------------------------------------------------
# Hand-written capabilities (`custom_capabilities`)
# ---------------------------------------------------------------------------

SYNC_ITEMS = {"function": "sync_items", "input": "SyncItemsInput", "outputs": ["SyncItemsOutput", "SyncedItem"]}


class CustomCapabilitiesTest(unittest.TestCase):
    def test_entries_are_read_with_their_ids(self):
        capabilities = cg.custom_capabilities({"custom_capabilities": [
            SYNC_ITEMS, {"function": "count_all", "input": "CountAllInput"},
        ]})
        self.assertEqual(
            [(c["function"], c["metaName"], c["input"], c["outputs"], c["id"]) for c in capabilities],
            [("sync_items", "SYNC_ITEMS", "SyncItemsInput", ["SyncItemsOutput", "SyncedItem"], "sync-items"),
             ("count_all", "COUNT_ALL", "CountAllInput", [], "count-all")],
        )
        self.assertEqual(cg.custom_capabilities({}), [])

    def test_malformed_entries_are_refused(self):
        cases = {
            "names `function` and `input`": [{"function": "sync_items"}],
            "and optionally `outputs`": [{**SYNC_ITEMS, "id": "sync"}],
            "outputs of `sync_items` are a list": [{**SYNC_ITEMS, "outputs": "SyncItemsOutput"}],
            "is no Rust name": [{**SYNC_ITEMS, "function": "sync-items"}],
            "`type` is no Rust name": [{**SYNC_ITEMS, "function": "type"}],
            "lists `sync_items` twice": [SYNC_ITEMS, SYNC_ITEMS],
            "is a list": {"function": "sync_items"},
        }
        for expected, entries in cases.items():
            with self.subTest(expected):
                with self.assertRaises(SystemExit) as stop:
                    cg.custom_capabilities({"custom_capabilities": entries})
                self.assertIn(expected, str(stop.exception.code))


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class RateLimitedTest(unittest.TestCase):
    def render(self, **agent):
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), sample_spec(), OPERATIONS, agent=agent)
            return cg.render(Path(tmp))

    def test_every_generated_capability_is_marked(self):
        text = self.render(rate_limited=True)
        attributes = re.findall(r"#\[capability\((.*?)\)\]", text, re.S)
        self.assertEqual(len(attributes), len(OPERATIONS))
        for attribute in attributes:
            self.assertIn("rate_limited = true", attribute)

    def test_without_it_nothing_changes(self):
        self.assertNotIn("rate_limited", self.render())
        self.assertEqual(self.render(rate_limited=False), self.render())

    def test_anything_but_a_boolean_is_refused(self):
        with self.assertRaises(SystemExit) as stop:
            self.render(rate_limited="yes")
        self.assertIn("agent.rate_limited in connector.yaml is true or false", str(stop.exception.code))


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class CustomCapabilitiesRenderTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), sample_spec(), OPERATIONS)
            cls.plain = cg.render(Path(tmp))
            write_crate(Path(tmp), sample_spec(), OPERATIONS, custom_capabilities=[SYNC_ITEMS])
            cls.text = cg.render(Path(tmp))
            cls.flat = re.sub(r"\s+", " ", cls.text)

    @staticmethod
    def compact(text: str) -> str:
        """`text` with rustfmt's line breaks inside tuples undone."""
        text = re.sub(r"\s+", " ", text)
        return re.sub(r",? \)", ")", re.sub(r"\( ", "(", text))

    def test_the_agent_lists_it_beside_the_generated_ones(self):
        text = self.compact(self.text)
        caps = text[text.index("let caps"):text.index("let input_types")]
        self.assertIn("&__CAPABILITY_META_LIST_ITEMS,", caps)
        self.assertIn("&crate::custom::__CAPABILITY_META_SYNC_ITEMS,", caps)
        self.assertIn('("SyncItemsInput", &crate::custom::__INPUT_META_SyncItemsInput as &InputTypeMeta)', text)
        for output in ("SyncItemsOutput", "SyncedItem"):
            self.assertIn(f'("{output}", &crate::custom::__OUTPUT_META_{output} as &OutputTypeMeta)', text)

    def test_the_component_exports_it(self):
        export = self.flat[self.flat.index("agent_component!"):]
        self.assertIn("list_items,", export)
        self.assertIn("crate::custom::sync_items,", export)

    def test_nothing_else_changes(self):
        # The file with the hand-written entries taken out is the file without them.
        without = re.sub(r"\(\"\w+\", &crate::custom::__\w+_META_\w+ as &\w+\), ", "", self.compact(self.text))
        without = re.sub(r"&?crate::custom::\w+, ", "", without)
        self.assertNotIn("custom", without)
        self.assertEqual(without, self.compact(self.plain))

    def test_an_id_a_generated_operation_has_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), sample_spec(), OPERATIONS,
                        custom_capabilities=[{"function": "list_items", "input": "ListAllItemsInput"}])
            with self.assertRaises(SystemExit) as stop:
                cg.render(Path(tmp))
        self.assertIn("`list_items` is the capability `list-items`, which a generated operation already is",
                      str(stop.exception.code))

    def test_an_id_on_a_one_line_attribute_is_refused_too(self):
        # A short summary, no description and no side effects: rustfmt writes
        # the generated `#[capability(...)]` on one line.
        spec = sample_spec()
        spec["paths"]["/count"]["get"]["summary"] = "Count"
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), spec, OPERATIONS,
                        custom_capabilities=[{"function": "count_items", "input": "CountAllItemsInput"}])
            with self.assertRaises(SystemExit) as stop:
                cg.render(Path(tmp))
            write_crate(Path(tmp), spec, OPERATIONS)
            self.assertRegex(cg.render(Path(tmp)), r'#\[capability\(module = "sample", id = "count-items", ')
        self.assertIn("`count_items` is the capability `count-items`", str(stop.exception.code))

    def refusal(self, entry: dict) -> str:
        with tempfile.TemporaryDirectory() as tmp:
            write_crate(Path(tmp), sample_spec(), OPERATIONS, custom_capabilities=[entry])
            with self.assertRaises(SystemExit) as stop:
                cg.render(Path(tmp))
        return str(stop.exception.code)

    def test_an_input_named_like_a_generated_input_is_refused(self):
        # Its metadata would replace `list-items`' input fields.
        message = self.refusal({"function": "list_everything", "input": "ListItemsInput"})
        self.assertIn("the input struct `ListItemsInput` is named like a generated input type", message)

    def test_an_output_named_like_a_generated_model_is_refused(self):
        # Its metadata would replace the fields of `Item`, which `list-items` returns.
        message = self.refusal({"function": "list_everything", "input": "ListEverythingInput",
                                "outputs": ["ListEverythingOutput", "Item"]})
        self.assertIn("the output struct `Item` is named like a generated output type", message)


# ---------------------------------------------------------------------------
# WordPress REST APIs (wordpress_source.py)
# ---------------------------------------------------------------------------

import wordpress_source as wp  # noqa: E402


def wordpress_index() -> dict:
    """A namespace's index as WordPress serves it with `?context=help`."""
    order_schema = {
        "$schema": "http://json-schema.org/draft-04/schema#", "title": "shop_order", "type": "object",
        "properties": {
            "id": {"type": "integer", "context": ["view", "edit"], "readonly": True},
            "date_paid": {"type": ["null", "string"], "format": "date-time", "context": ["view"]},
            "date_created": {"type": "date-time", "context": ["view"]},
            "total": {"type": "string"},
            "prices_include_tax": {"type": "bool"},
            "value": {"type": "mixed"},
            "price": {"type": ["number", "string"]},
            "meta_data": {"type": "array", "items": {"type": "object", "properties": []}},
        },
    }
    order_args = {
        "currency": {"type": "string", "default": "USD", "enum": ["USD", "EUR"], "required": False},
        "status": {"type": "string", "default": "pending", "required": False},
        "line_items": {"type": "array", "items": {"type": "object", "properties": {
            "product_id": {"type": "integer", "required": True}, "quantity": {"type": "integer"}}}},
        "customer_id": {"type": "integer", "required": True},
    }
    return {
        "namespace": "wc/v3",
        "routes": {
            "/wc/v3": {"namespace": "wc/v3", "methods": ["GET"], "endpoints": [{"methods": ["GET"], "args": {}}]},
            "/wc/v3/orders": {"methods": ["GET", "POST"], "schema": order_schema, "endpoints": [
                {"methods": ["GET"], "args": {
                    "page": {"type": "integer", "default": 1, "minimum": 1, "required": False},
                    "context": {"type": "string", "enum": ["view", "edit"], "default": "view"},
                    "status": {"type": "array", "default": "any", "items": {"type": "string"}},
                    "include": {"type": "array", "default": [], "items": {"type": "integer"}},
                    "dates_are_gmt": {"type": "boolean", "default": False},
                }},
                {"methods": ["POST"], "args": order_args},
            ]},
            "/wc/v3/orders/(?P<id>[\\d]+)": {"methods": ["GET", "POST", "PUT", "PATCH", "DELETE"],
                                              "schema": order_schema, "endpoints": [
                {"methods": ["GET"], "args": {"id": {"type": "integer", "description": "The order's ID."}}},
                {"methods": ["POST", "PUT", "PATCH"], "args": {"id": {"type": "integer"}, **order_args}},
                {"methods": ["DELETE"], "args": {"id": {"type": "integer"},
                                                 "force": {"type": "boolean", "default": False}}},
            ]},
            "/wc/v3/orders/batch": {"methods": ["POST", "PUT", "PATCH"], "schema": {
                "title": "batch", "type": "object", "properties": {"create": {"type": "array"}}},
                "endpoints": [{"methods": ["POST", "PUT", "PATCH"], "args": {"create": {"type": "array"}}}]},
            "/wc/v3/orders/(?P<order_id>[\\d]+)/notes/(?P<id>[\\d]+)": {"methods": ["GET"], "schema": {
                "title": "order_note", "type": "object", "properties": {"note": {"type": "string"}}},
                "endpoints": [{"methods": ["GET"], "args": []}]},
            "/wc/v3/settings/batch": {"methods": ["POST"], "endpoints": [{"methods": ["POST"], "args": {}}]},
            "/wc/v3/settings/(?P<group_id>[\\w-]+)/batch": {"methods": ["POST"],
                                                             "endpoints": [{"methods": ["POST"], "args": {}}]},
            "/wc/v3/system_status/tools/(.+)": {"methods": ["GET"], "endpoints": [{"methods": ["GET"]}]},
            "/wp/v2/posts": {"methods": ["GET"], "endpoints": [{"methods": ["GET"], "args": {}}]},
        },
    }


class WordPressSourceTest(unittest.TestCase):
    """`format: wordpress`: a namespace's index as OpenAPI."""

    def setUp(self):
        with contextlib.redirect_stdout(io.StringIO()) as self.notes:
            self.spec = wp.openapi_spec(wordpress_index())

    def op(self, method: str, path: str) -> dict:
        return self.spec["paths"][path][method]

    def test_paths_are_relative_to_the_namespace(self):
        self.assertEqual(self.spec["servers"], [{"url": "/wp-json/wc/v3"}])
        self.assertEqual(sorted(self.spec["paths"]), [
            "/orders", "/orders/batch", "/orders/{id}", "/orders/{order_id}/notes/{id}",
            "/settings/batch", "/settings/{group_id}/batch"])
        # The namespace's own index, another namespace, and a group without a name.
        self.assertIn("note: skipped route `/wc/v3/system_status/tools/(.+)`", self.notes.getvalue())

    def test_path_parameters_take_the_type_of_their_pattern(self):
        note = self.op("get", "/orders/{order_id}/notes/{id}")
        self.assertEqual([(p["name"], p["in"], p["required"], p["schema"]) for p in note["parameters"]],
                         [("order_id", "path", True, {"type": "integer"}),
                          ("id", "path", True, {"type": "integer"})])
        batch = self.op("post", "/settings/{group_id}/batch")
        self.assertEqual(batch["parameters"][0]["schema"], {"type": "string"})
        order = self.op("get", "/orders/{id}")
        self.assertEqual(order["parameters"][0]["description"], "The order's ID.")

    def test_an_update_is_a_put_and_a_batch_a_post(self):
        self.assertEqual(sorted(self.spec["paths"]["/orders/{id}"]), ["delete", "get", "put"])
        self.assertEqual(sorted(self.spec["paths"]["/orders/batch"]), ["post"])

    def test_operations_are_named_after_the_path(self):
        names = {(method, path): op["operationId"]
                 for path, item in self.spec["paths"].items() for method, op in item.items()}
        self.assertEqual(names, {
            ("get", "/orders"): "listOrders",
            ("post", "/orders"): "createOrder",
            ("get", "/orders/{id}"): "getOrder",
            ("put", "/orders/{id}"): "updateOrder",
            ("delete", "/orders/{id}"): "deleteOrder",
            ("post", "/orders/batch"): "batchOrders",
            ("get", "/orders/{order_id}/notes/{id}"): "getOrderNote",
            # Two that would share a name: the one with parameters is named after them.
            ("post", "/settings/batch"): "batchSettings",
            ("post", "/settings/{group_id}/batch"): "batchSettingsByGroupId",
        })

    def test_reads_and_deletes_take_their_arguments_in_the_query(self):
        listing = {p["name"]: p for p in self.op("get", "/orders")["parameters"]}
        self.assertEqual(listing["page"]["schema"], {"type": "integer", "minimum": 1, "default": 1})
        self.assertNotIn("required", listing["page"])
        self.assertEqual(listing["context"]["schema"], {"type": "string", "enum": ["view", "edit"], "default": "view"})
        # A default that does not fit its type is dropped.
        self.assertEqual(listing["status"]["schema"], {"type": "array", "items": {"type": "string"}})
        self.assertEqual(listing["include"]["schema"], {"type": "array", "default": [], "items": {"type": "integer"}})
        delete = {p["name"]: p for p in self.op("delete", "/orders/{id}")["parameters"]}
        self.assertEqual(delete["force"]["schema"], {"type": "boolean", "default": False})

    def test_writes_take_a_json_body_without_defaults(self):
        for method, path in (("post", "/orders"), ("put", "/orders/{id}")):
            body = self.op(method, path)["requestBody"]
            self.assertTrue(body["required"])
            schema = body["content"]["application/json"]["schema"]
            self.assertEqual(sorted(schema["properties"]), ["currency", "customer_id", "line_items", "status"])
            self.assertEqual(schema["required"], ["customer_id"])
            # The store's own currency is no default of a step's.
            self.assertEqual(schema["properties"]["currency"], {"type": "string", "enum": ["USD", "EUR"]})
            self.assertEqual(schema["properties"]["status"], {"type": "string"})
            self.assertEqual(schema["properties"]["line_items"]["items"]["required"], ["product_id"])
        self.assertNotIn("parameters", self.op("post", "/orders"))

    def test_wordpress_types_become_json_schema_types(self):
        order = self.spec["components"]["schemas"]["shop_order"]
        self.assertNotIn("$schema", order)
        properties = order["properties"]
        self.assertEqual(properties["id"], {"type": "integer", "readOnly": True})
        self.assertEqual(properties["date_paid"], {"type": ["string", "null"], "format": "date-time"})
        self.assertEqual(properties["date_created"], {"type": "string", "format": "date-time"})
        self.assertEqual(properties["prices_include_tax"], {"type": "boolean"})
        self.assertEqual(properties["value"], {})
        self.assertEqual(properties["price"], {})
        self.assertEqual(properties["meta_data"], {"type": "array", "items": {"type": "object"}})

    def test_a_collection_answers_a_list_and_a_create_201(self):
        ref = {"$ref": "#/components/schemas/shop_order"}
        answer = lambda method, path: self.op(method, path)["responses"]
        self.assertEqual(answer("get", "/orders"), {"200": {"description": "OK", "content": {
            "application/json": {"schema": {"type": "array", "items": ref}}}}})
        self.assertEqual(answer("post", "/orders"), {"201": {"description": "Created", "content": {
            "application/json": {"schema": ref}}}})
        for method in ("get", "put", "delete"):
            self.assertEqual(answer(method, "/orders/{id}")["200"]["content"]["application/json"]["schema"], ref)
        self.assertEqual(list(answer("post", "/orders/batch")), ["200"])
        self.assertEqual(answer("post", "/settings/batch"), {"200": {"description": "OK"}})

    def test_the_converted_spec_slices(self):
        sliced = cg.slice_specs([({"operations": ["listOrders", "createOrder", "getOrderNote"]}, self.spec)], {})
        self.assertEqual(sorted(sliced["paths"]), ["/orders", "/orders/{order_id}/notes/{id}"])
        self.assertEqual(sorted(sliced["components"]["schemas"]), ["order_note", "shop_order"])

    def test_an_index_that_is_none_or_without_schemas_fails(self):
        index = wordpress_index()
        for route in index["routes"].values():
            route.pop("schema", None)
        for document, said in (({"openapi": "3.1.0"}, "`namespace` and `routes`"), (index, "?context=help")):
            with self.subTest(said), self.assertRaises(SystemExit) as raised:
                wp.openapi_spec(document)
            self.assertIn(said, str(raised.exception))

    def test_two_operations_that_still_share_a_name_fail(self):
        # `/orders/{id}/notes` and `/order/{id}/notes` are both `listOrderNotesById`.
        index = wordpress_index()
        for owner in ("orders", "order"):
            index["routes"][f"/wc/v3/{owner}/(?P<id>[\\d]+)/notes"] = {
                "methods": ["GET"], "endpoints": [{"methods": ["GET"], "args": {}}]}
        with contextlib.redirect_stdout(io.StringIO()), self.assertRaises(SystemExit) as raised:
            wp.openapi_spec(index)
        self.assertIn("would both be", str(raised.exception))


class WordPressFetchTest(unittest.TestCase):
    """`fetch` converts a pinned index that says `format: wordpress`."""

    def crate(self, root: Path, fmt: str) -> Path:
        raw = json.dumps(wordpress_index()).encode()
        (root / "index.json").write_bytes(raw)
        (root / "connector.yaml").write_text(yaml.safe_dump({
            "agent": {"id": "shop", "name": "Shop", "description": "Shop.", "integration_id": "shop_key",
                      "error_prefix": "SHOP"},
            "spec": {"path": "index.json", "sha256": hashlib.sha256(raw).hexdigest(), "format": fmt},
            "operations": ["listOrders", "deleteOrder"],
        }))
        return root

    def test_fetch_slices_the_converted_index(self):
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()):
            crate = self.crate(Path(tmp), "wordpress")
            cg.fetch(crate)
            sliced = json.loads((crate / "spec.slice.json").read_text())
        self.assertEqual(sliced["servers"], [{"url": "/wp-json/wc/v3"}])
        self.assertEqual({op["operationId"] for item in sliced["paths"].values() for op in item.values()},
                         {"listOrders", "deleteOrder"})

    def test_an_unknown_format_fails(self):
        with tempfile.TemporaryDirectory() as tmp, self.assertRaises(SystemExit) as raised:
            cg.fetch(self.crate(Path(tmp), "drupal"))
        self.assertIn("spec format `drupal`", str(raised.exception))


# ---------------------------------------------------------------------------
# GraphQL APIs (graphql_source.py)
# ---------------------------------------------------------------------------

try:
    import graphql
    import graphql_source as gs
except ImportError:  # graphql-core is not installed
    gs = None

SAMPLE_SCHEMA = TESTDATA / "sample-schema.graphql"

GET_ITEM = """
# Comments and layout are not sent.
query getItem($id: ID!) {
  item(id: $id) {
    id
    name
    status
    price
    owner { email }
    parts(first: 5) {
      nodes { label }
      pageInfo { hasNextPage endCursor }
    }
  }
}
"""

CREATE_ITEM = """
mutation createItem($name: String!, $price: Money, $status: ItemStatus) {
  itemCreate(input: {name: $name, price: $price, status: $status}) {
    item { id name }
    userErrors { field message }
  }
}
"""


def graphql_crate(crate: Path, documents: dict, sha256: str = None, **graphql) -> None:
    """A crate generated from the sample schema, with `documents` as its
    operations (name -> text)."""
    schema_text = SAMPLE_SCHEMA.read_text()
    (crate / "schema.graphql").write_text(schema_text)
    pin = sha256 or hashlib.sha256(
        gs.canonical_sdl(gs.schema_from_text(schema_text, "schema")).encode()).hexdigest()
    (crate / "operations").mkdir(exist_ok=True)
    for name, text in documents.items():
        (crate / "operations" / f"{name}.graphql").write_text(text)
    (crate / "connector.yaml").write_text(yaml.safe_dump({
        "agent": {
            "id": "sample",
            "name": "Sample",
            "description": "Sample GraphQL agent.",
            "integration_id": "sample_token",
            "error_prefix": "SAMPLE",
        },
        "graphql": {
            "schema": {"path": "schema.graphql", "sha256": pin},
            "path": "/graphql",
            "scalars": {"Money": "string"},
            **graphql,
        },
        "operations": list(documents),
    }))


def fetched(documents: dict, **graphql) -> tuple:
    """`fetch` on a sample crate: the slice, and what `fetch` printed."""
    with tempfile.TemporaryDirectory() as tmp:
        crate = Path(tmp)
        graphql_crate(crate, documents, **graphql)
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            cg.fetch(crate)
        return json.loads((crate / "spec.slice.json").read_text()), out.getvalue()


def refused(documents: dict, **graphql) -> str:
    """What `fetch` stops with."""
    with tempfile.TemporaryDirectory() as tmp:
        graphql_crate(Path(tmp), documents, **graphql)
        with contextlib.redirect_stdout(io.StringIO()), unittest.TestCase().assertRaises(SystemExit) as stop:
            cg.fetch(Path(tmp))
        return str(stop.exception.code)


def body_schema(op: dict) -> dict:
    return op["requestBody"]["content"]["application/json"]["schema"]


@unittest.skipUnless(gs, "graphql-core is not installed")
class GraphqlTest(unittest.TestCase):
    def test_a_query_is_a_read_whose_variables_are_inputs(self):
        sliced, _ = fetched({"getItem": GET_ITEM})
        op = operation(sliced, "getItem")
        self.assertNotIn("x-runtara-side-effects", op)
        self.assertEqual(op["x-runtara-graphql-field"], "item")
        self.assertEqual(op["x-runtara-graphql-path"], "/graphql")
        self.assertEqual(op["x-runtara-summary"], "Get Item")
        self.assertEqual(op["description"], "Returns an item by its ID.")
        body = body_schema(op)
        self.assertEqual(body["required"], ["id"])
        # A variable is described by the argument it is passed to.
        self.assertEqual(body["properties"]["id"]["description"], "The ID of the item.")
        self.assertEqual(body["properties"]["id"]["x-runtara-label"], "ID")

    def test_the_operation_is_sent_as_graphql_prints_it(self):
        sliced, _ = fetched({"getItem": GET_ITEM})
        document = operation(sliced, "getItem")["x-runtara-graphql-document"]
        self.assertTrue(document.startswith("query getItem($id: ID!) {\n  item(id: $id) {"), document)
        self.assertNotIn("#", document)

    def test_the_result_is_what_the_field_returns(self):
        sliced, _ = fetched({"getItem": GET_ITEM})
        schemas = sliced["components"]["schemas"]
        response = operation(sliced, "getItem")["responses"]["200"]["content"]["application/json"]["schema"]
        self.assertEqual(response, {"$ref": "#/components/schemas/GetItemResult"})
        result = schemas["GetItemResult"]
        self.assertEqual(sorted(result["properties"]), ["id", "name", "owner", "parts", "price", "status"])
        self.assertEqual(result["properties"]["status"]["enum"], ["ACTIVE", "DRAFT"])
        self.assertEqual(result["properties"]["price"]["type"], "string")
        # Objects inside the result are named after the operation and their keys.
        self.assertEqual(
            sorted(schemas),
            ["GetItemOwner", "GetItemParts", "GetItemPartsNodes", "GetItemPartsPageInfo", "GetItemResult"],
        )
        self.assertEqual(schemas["GetItemParts"]["properties"]["nodes"]["items"],
                         {"$ref": "#/components/schemas/GetItemPartsNodes"})

    def test_descriptions_read_as_text(self):
        sliced, _ = fetched({"getItem": GET_ITEM})
        self.assertEqual(
            sliced["components"]["schemas"]["GetItemResult"]["description"],
            "A thing in the shop. See the docs for how items are priced.",
        )

    def test_markdown_keeps_lists_tables_and_code(self):
        text = "Use it to:\n\n- list items\n  and parts\n- count them\n\n| a | b |\n| - | - |\n\n```\nx\ny\n```"
        self.assertEqual(
            gs.markdown_text(text),
            "Use it to:\n\n- list items and parts\n- count them\n\n| a | b |\n| - | - |\n\n```\nx\ny\n```",
        )

    def test_markdown_code_is_kept_as_written(self):
        text = ("Example:\n\n    mutation {\n      foo\n    }\n\nSee [the docs](https://x.example)\nfor more.\n\n"
                "```\nquery { a } # [not](https://a.link)\n```\nOne\n    two")
        self.assertEqual(
            gs.markdown_text(text),
            "Example:\n\n    mutation {\n      foo\n    }\n\nSee the docs for more.\n\n"
            "```\nquery { a } # [not](https://a.link)\n```\nOne two",
        )

    def test_a_mutation_has_side_effects(self):
        sliced, _ = fetched({"createItem": CREATE_ITEM}, user_errors="userErrors")
        op = operation(sliced, "createItem")
        self.assertTrue(op["x-runtara-side-effects"])
        self.assertEqual(op["x-runtara-graphql-field"], "itemCreate")
        body = body_schema(op)
        self.assertEqual(body["required"], ["name"])
        # Described by the input field the variable fills.
        self.assertEqual(body["properties"]["price"]["description"], "The price to sell it at.")
        self.assertEqual(body["properties"]["status"]["enum"], ["ACTIVE", "DRAFT"])
        result = sliced["components"]["schemas"]["CreateItemResult"]
        self.assertEqual(result["properties"]["userErrors"]["items"],
                         {"$ref": "#/components/schemas/CreateItemUserErrors"})

    def test_inputs_that_may_be_null_can_be_sent_as_null(self):
        sliced, _ = fetched({
            "byLabels": """
                query byLabels($labels: [String], $first: Int = 3, $query: String!) {
                  items(first: $first, labels: $labels, query: $query) { id }
                }""",
            "createFromInput": """
                mutation createFromInput($input: ItemInput!) {
                  itemCreate(input: $input) { item { id } userErrors { message } }
                }""",
        })
        variables = body_schema(operation(sliced, "byLabels"))["properties"]
        # Nullable: an explicit null is sent, and stays apart from leaving the
        # input out (which applies the default of 3).
        self.assertTrue(variables["first"]["nullable"])
        self.assertEqual(variables["first"]["default"], 3)
        self.assertTrue(variables["labels"]["nullable"])
        self.assertEqual(variables["labels"]["items"], {"type": "string", "nullable": True})
        # `String!` cannot be null.
        self.assertNotIn("nullable", variables["query"])
        fields = sliced["components"]["schemas"]["ItemInput"]["properties"]
        self.assertNotIn("nullable", fields["name"])
        self.assertTrue(fields["price"]["nullable"])
        # A field with a default, of a nullable type, can still be sent as null.
        self.assertTrue(fields["status"]["nullable"])
        # `[String!]`: the list may be null, its items not.
        self.assertTrue(fields["tags"]["nullable"])
        self.assertNotIn("nullable", fields["tags"]["items"])
        # An input object variable of a nullable type keeps its model.
        legacy = body_schema(operation(fetched({"legacy": """
            mutation legacy($item: ItemInput) {
              itemCreate(input: {name: "A"}, legacy: $item) { item { id } userErrors { message } }
            }"""})[0], "legacy"))["properties"]["item"]
        self.assertEqual((legacy["allOf"], legacy["nullable"]), ([{"$ref": "#/components/schemas/ItemInput"}], True))

    def test_a_default_makes_an_input_optional(self):
        sliced, _ = fetched({"listItems": "query listItems($first: Int = 25) { items(first: $first) { id } }"})
        op = operation(sliced, "listItems")
        first = body_schema(op)["properties"]["first"]
        self.assertNotIn("required", body_schema(op))
        self.assertEqual((first["default"], first["x-runtara-default"]), (25, "25"))
        self.assertEqual(first["format"], "int64")
        response = op["responses"]["200"]["content"]["application/json"]["schema"]
        self.assertEqual(response, {"type": "array", "items": {"$ref": "#/components/schemas/ListItemsResult"}})

    def test_an_input_object_variable_is_a_model(self):
        sliced, _ = fetched({"createFromInput": """
            mutation createFromInput($input: ItemInput!) {
              itemCreate(input: $input) { item { id } userErrors { message } }
            }"""})
        item_input = sliced["components"]["schemas"]["ItemInput"]
        # `status` has a default, so only `name` is required.
        self.assertEqual(item_input["required"], ["name"])
        self.assertEqual(sorted(item_input["properties"]), ["name", "oldName", "price", "status", "tags"])
        self.assertTrue(item_input["properties"]["oldName"]["deprecated"])

    def test_fragments_on_different_types_may_share_a_key(self):
        sliced, _ = fetched({"findOwner": """
            query findOwner($id: ID!) {
              node(id: $id) {
                ... on Item { owner { email } }
                ... on Order { owner { name } }
              }
            }"""})
        schemas = sliced["components"]["schemas"]
        self.assertEqual(schemas["FindOwnerResult"]["properties"]["owner"]["allOf"],
                         [{"$ref": "#/components/schemas/FindOwnerOwner"}])
        owner = schemas["FindOwnerOwner"]
        # Each fragment's fields, read from its own type (`User`, `Customer`).
        self.assertEqual(sorted(owner["properties"]), ["email", "name"])
        self.assertNotIn("description", owner)

    def test_list_items_may_be_null(self):
        sliced, _ = fetched({
            "many": "query many($ids: [ID!]!) { nodes(ids: $ids) { id } }",
            "itemLabels": "query itemLabels($id: ID!) { item(id: $id) { labels tags } }",
        })
        response = operation(sliced, "many")["responses"]["200"]["content"]["application/json"]["schema"]
        self.assertEqual(response, {"type": "array", "items": {
            "allOf": [{"$ref": "#/components/schemas/ManyResult"}], "nullable": True}})
        labels = sliced["components"]["schemas"]["ItemLabelsResult"]["properties"]
        self.assertEqual(labels["labels"]["items"], {"type": "string", "nullable": True})
        self.assertEqual(labels["tags"]["items"], {"type": "string"})

    def test_introspection_asks_for_deprecated_inputs(self):
        schema_text = SAMPLE_SCHEMA.read_text()
        schema = gs.schema_from_text(schema_text, "sdl")
        answer = graphql.graphql_sync(schema, gs.introspection_query())
        introspected = gs.schema_from_text(json.dumps({"data": answer.data}), "introspection")
        # The same schema whichever way it is read, so it pins the same.
        self.assertEqual(gs.canonical_sdl(introspected), gs.canonical_sdl(schema))
        self.assertIn('legacy: ItemInput @deprecated(reason: "Use `input`.")', gs.canonical_sdl(introspected))

    def test_deprecated_arguments_and_input_fields_are_noted(self):
        _, printed = fetched({"legacyCreate": """
            mutation legacyCreate($name: String!, $old: String) {
              itemCreate(input: {name: $name, oldName: $old}, legacy: {name: $name}) { item { id } }
            }"""})
        self.assertIn("argument `itemCreate(legacy:)` is deprecated: Use `input`.", printed)
        self.assertIn("input field `ItemInput.oldName` is deprecated: Use `name`.", printed)

    def test_user_errors_may_be_selected_through_a_fragment(self):
        sliced, _ = fetched({"createViaFragment": """
            mutation createViaFragment { itemCreate(input: {name: "A"}) { ...Payload } }
            fragment Payload on ItemCreatePayload { item { id } userErrors { message } }"""},
                            user_errors="userErrors")
        result = sliced["components"]["schemas"]["CreateViaFragmentResult"]
        self.assertEqual(sorted(result["properties"]), ["item", "userErrors"])

    def test_a_variable_the_platform_sets_is_refused(self):
        message = refused({"clash": "query clash($connection_id: ID!) { item(id: $connection_id) { id } }"})
        self.assertIn("rename the variable", message)

    def test_fragments_and_aliases_are_merged(self):
        sliced, _ = fetched({"findNode": """
            query findNode($id: ID!) {
              node(id: $id) {
                __typename
                id
                ... on Item { title: name }
                ...UserFields
              }
            }
            fragment UserFields on User { email }"""})
        result = sliced["components"]["schemas"]["FindNodeResult"]
        self.assertEqual(sorted(result["properties"]), ["__typename", "email", "id", "title"])

    def test_a_deprecated_field_is_noted(self):
        _, printed = fetched({"oldItem": "query oldItem($id: ID!) { item(id: $id) { oldName } }"})
        self.assertIn("`Item.oldName` is deprecated: Use `name`.", printed)

    def test_refusals(self):
        cases = {
            "subscriptions are not supported": {
                "watch": "subscription watch { itemChanged { id } }"},
            "select exactly one top-level field": {
                "two": "query two { version item(id: \"1\") { id } }"},
            "name it `named`": {"named": "query other { version }"},
            "not valid against the schema": {
                "bad": "query bad($id: ID!) { item(id: $id) { colour } }"},
            "['DateTime'] have no type": {
                "created": "query created($id: ID!) { item(id: $id) { createdAt } }"},
            'contains `"##`': {"hashes": 'query hashes { search(text: "\\"##") { __typename } }'},
            "holds 2 operations": {"pair": "query pair { version }\nquery other { version }"},
            "asks about the schema itself": {"typeInfo": 'query typeInfo { __type(name: "Item") { name } }'},
            "Syntax Error": {"broken": "query broken { item(id: "},
        }
        for expected, documents in cases.items():
            with self.subTest(expected):
                self.assertIn(expected, refused(documents))

    def test_a_mutation_must_select_its_user_errors(self):
        message = refused({"createItem": "mutation createItem { itemCreate(input: {name: \"A\"}) { item { id } } }"},
                          user_errors="userErrors")
        self.assertIn("select `userErrors`", message)

    def test_user_errors_must_always_be_in_the_answer(self):
        conditional = {
            "skipped field": "itemCreate(input: {name: \"A\"}) { item { id } userErrors @skip(if: true) { message } }",
            "included field": "itemCreate(input: {name: \"A\"}) { item { id } userErrors @include(if: $on) { message } }",
            "inline fragment": "itemCreate(input: {name: \"A\"}) { item { id } ... @include(if: $on) { userErrors { message } } }",
            "fragment spread": "itemCreate(input: {name: \"A\"}) { item { id } ...Errors @skip(if: $on) }",
            "aliased": "itemCreate(input: {name: \"A\"}) { item { id } refused: userErrors { message } }",
        }
        fragment = "\nfragment Errors on ItemCreatePayload { userErrors { message } }"
        for case, selection in conditional.items():
            with self.subTest(case):
                variables = "($on: Boolean = true)" if "$on" in selection else ""
                document = f"mutation createItem{variables} {{ {selection} }}"
                if "...Errors" in selection:
                    document += fragment
                self.assertIn("so that it is always in the answer",
                              refused({"createItem": document}, user_errors="userErrors"))
        # Conditionally in one place and always in another is enough.
        fetched({"createItem": "mutation createItem($on: Boolean = true) { itemCreate(input: {name: \"A\"}) "
                               "{ item { id } userErrors @include(if: $on) { field } ...Errors } }" + fragment},
                user_errors="userErrors")

    def test_scalars_must_be_the_schemas(self):
        self.assertIn("are no custom scalar", refused({"getItem": GET_ITEM}, scalars={"Item": "string"}))

    def test_the_schema_is_pinned(self):
        message = refused({"getItem": GET_ITEM}, sha256="0" * 64)
        self.assertIn("changed: sha256 of its sorted SDL is", message)

    def test_an_operation_edited_without_fetch_is_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            graphql_crate(crate, {"getItem": GET_ITEM})
            with contextlib.redirect_stdout(io.StringIO()):
                cg.fetch(crate)
            document = crate / "operations" / "getItem.graphql"
            # Layout and comments are not the operation.
            document.write_text("query getItem($id: ID!) { item(id: $id) { id name status price owner { email } "
                                "parts(first: 5) { nodes { label } pageInfo { hasNextPage endCursor } } } }")
            self.assertEqual(gs.document_drift(cg.load_config(crate), crate,
                                               json.loads((crate / "spec.slice.json").read_text())), [])
            document.write_text(GET_ITEM.replace("    name\n", "    name\n    tags\n"))
            problems = cg.drift(crate)
            self.assertIn("operations/getItem.graphql does not match spec.slice.json", problems)
            # An API version bump in the endpoint, without `fetch`.
            config = yaml.safe_load((crate / "connector.yaml").read_text())
            config["graphql"]["path"] = "/v2/graphql"
            (crate / "connector.yaml").write_text(yaml.safe_dump(config))
            self.assertIn("graphql.path `/v2/graphql` is not the endpoint in spec.slice.json", cg.drift(crate))


@unittest.skipUnless(gs and generator_available(), "graphql-core or openapi-generator-cli is not installed")
class GraphqlRenderTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with tempfile.TemporaryDirectory() as tmp:
            graphql_crate(Path(tmp), {
                "getItem": GET_ITEM,
                "createItem": CREATE_ITEM,
                "many": "query many($ids: [ID!]!) { nodes(ids: $ids) { id } }",
                "itemLabels": "query itemLabels($id: ID!) { item(id: $id) { labels } }",
                "byLabels": "query byLabels($labels: [String], $first: Int = 3) "
                            "{ items(first: $first, labels: $labels) { id } }",
            }, user_errors="userErrors")
            with contextlib.redirect_stdout(io.StringIO()):
                cg.fetch(Path(tmp))
            cls.text = cg.render(Path(tmp))
            cls.flat = re.sub(r"\s+", " ", cls.text)

    def test_the_operation_is_sent_to_the_endpoint(self):
        self.assertIn('const DOCUMENT: &str = r##"query getItem($id: ID!) {', self.text)
        self.assertIn('kit::Request::new("POST", String::from("/graphql"))', self.flat)
        self.assertIn('.graphql(DOCUMENT, "item", true, variables, "SAMPLE")', self.flat)
        self.assertIn('.graphql( DOCUMENT, "itemCreate", false, variables, "SAMPLE", )', self.flat)

    def test_variables_are_the_inputs(self):
        self.assertIn('let variables = kit::Body::new().field("id", &self.id);', self.flat)
        self.assertIn('.field("name", &self.name)', self.flat)
        self.assertIn('.field_opt("price", &self.price)', self.flat)
        self.assertIn("pub name: String,", self.text)

    def test_an_input_that_may_be_null_tells_null_from_left_out(self):
        # Option<Option<T>>: None is left out (the default applies), Some(None)
        # is sent as null.
        self.assertIn("pub price: Option<Option<String>>,", self.text)
        self.assertIn("pub first: Option<Option<i64>>,", self.text)
        self.assertIn("pub labels: Option<Option<Vec<Option<String>>>>,", self.text)
        self.assertIn('rename = "first", default, skip_serializing_if = "Option::is_none", '
                      'deserialize_with = "kit::nullable"', self.flat)
        self.assertIn('.field_opt("first", &self.first)', self.flat)

    def test_the_result_is_returned_typed(self):
        # `item(id:)` may be null, yet the capability returns the item: the kit
        # reports a null top-level field as an error, never as a null result.
        self.assertIn("-> Result<GetItemResult, AgentError>", self.flat)
        self.assertIn("-> Result<CreateItemResult, AgentError>", self.flat)
        self.assertIn("pub user_errors: Option<Vec<CreateItemUserErrors>>,", self.text)

    def test_list_items_that_may_be_null_are_options(self):
        self.assertIn("-> Result<Vec<Option<ManyResult>>, AgentError>", self.flat)
        self.assertIn("pub labels: Option<Vec<Option<String>>>,", self.text)

    def test_nothing_of_the_rest_api_template(self):
        self.assertNotIn("query_opt", self.text)
        self.assertNotIn("json_body", self.text)


@unittest.skipUnless(generator_available(), "openapi-generator-cli is not installed")
class FormBodyAndNamedEndpointTest(unittest.TestCase):
    def test_form_body_and_named_endpoints_slice_and_render(self):
        api_spec = {
            "openapi": "3.0.1",
            "info": {"title": "Core", "version": "1"},
            "servers": [{"url": "https://api.example.com"}],
            "paths": {
                "/2010-04-01/Accounts/{AccountSid}/Messages.json": {
                    "parameters": [{"name": "AccountSid", "in": "path", "required": True, "schema": {"type": "string"}}],
                    "post": {
                        "operationId": "createMessage",
                        "requestBody": {
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "required": ["To"],
                                        "properties": {
                                            "To": {"type": "string"},
                                            "Body": {"type": "string"},
                                            "MediaUrl": {"type": "array", "items": {"type": "string"}},
                                        },
                                    }
                                }
                            }
                        },
                        "responses": {"201": {"description": "ok", "content": {"application/json": {
                            "schema": {"type": "object", "properties": {"sid": {"type": "string"}}},
                        }}}},
                    },
                },
            },
        }
        lookup_spec = {
            "openapi": "3.0.1",
            "info": {"title": "Lookups", "version": "2"},
            "servers": [{"url": "https://lookups.example.com"}],
            "paths": {
                "/v2/PhoneNumbers/{PhoneNumber}": {
                    "get": {
                        "operationId": "fetchPhoneNumber",
                        "parameters": [{"name": "PhoneNumber", "in": "path", "required": True, "schema": {"type": "string"}}],
                        "responses": {"200": {"description": "ok", "content": {"application/json": {
                            "schema": {"type": "object", "properties": {"valid": {"type": "boolean"}}},
                        }}}},
                    },
                },
            },
        }
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            api_raw = json.dumps(api_spec).encode()
            lookup_raw = json.dumps(lookup_spec).encode()
            (crate / "api.json").write_bytes(api_raw)
            (crate / "lookups.json").write_bytes(lookup_raw)
            import hashlib
            config = {
                "agent": {
                    "id": "sample",
                    "name": "Sample",
                    "description": "Sample multi-endpoint form API.",
                    "integration_id": "sample_creds",
                    "error_prefix": "SAMPLE",
                },
                "specs": [
                    {
                        "name": "Api",
                        "path": "api.json",
                        "sha256": hashlib.sha256(api_raw).hexdigest(),
                        "connection_path_prefix": "/2010-04-01/Accounts/{AccountSid}",
                        "operations": ["createMessage"],
                    },
                    {
                        "name": "Lookups",
                        "path": "lookups.json",
                        "sha256": hashlib.sha256(lookup_raw).hexdigest(),
                        "endpoint": "lookups",
                        "operations": ["fetchPhoneNumber"],
                    },
                ],
            }
            (crate / "connector.yaml").write_text(yaml.safe_dump(config))
            with contextlib.redirect_stdout(io.StringIO()):
                cg.fetch(crate)
            sliced = json.loads((crate / "spec.slice.json").read_text())
            # spec.slice.json keeps the real media type and per-spec prefix / endpoint.
            msg_op = operation(sliced, "createMessage")
            self.assertEqual(list(msg_op["requestBody"]["content"]), ["application/x-www-form-urlencoded"])
            self.assertTrue(msg_op["requestBody"]["x-runtara-form-body"])
            self.assertNotIn("x-runtara-endpoint", msg_op)
            self.assertIn("/Messages.json", sliced["paths"])
            lookup_op = operation(sliced, "fetchPhoneNumber")
            self.assertEqual(lookup_op["x-runtara-endpoint"], "lookups")
            self.assertEqual(cg.drift(crate), [])

            text = cg.render(crate)
            flat = re.sub(r"\s+", " ", text)
            self.assertIn('request.form_body( kit::Body::new()', flat)
            self.assertIn('.field("To", &self.to)', flat)
            self.assertIn('.field_opt("MediaUrl", &self.media_url)', flat)
            self.assertIn('kit::Request::new("GET", path).endpoint("lookups")', flat)
            self.assertNotIn("json_body", text)

            # Changing a spec's endpoint without re-running `fetch` is caught by `drift`.
            config["specs"][1]["endpoint"] = "verify"
            (crate / "connector.yaml").write_text(yaml.safe_dump(config))
            self.assertTrue(any("endpoint" in p for p in cg.drift(crate)))

    def test_unescaped_query_names_and_unflattened_form_bodies(self):
        spec = {
            "openapi": "3.0.1",
            "info": {"title": "Sample", "version": "1"},
            "servers": [{"url": "https://api.example.com"}],
            "paths": {
                "/Messages.json": {
                    "get": {
                        "operationId": "listMessages",
                        "parameters": [
                            {"name": "DateSent<", "in": "query", "schema": {"type": "string"}},
                            {"name": "DateSent>", "in": "query", "schema": {"type": "string"}},
                        ],
                        "responses": {"200": {"description": "ok"}},
                    },
                    "post": {
                        "operationId": "postRawForm",
                        "requestBody": {
                            "required": True,
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {"type": "object"}
                                }
                            },
                        },
                        "responses": {"200": {"description": "ok"}},
                    },
                    "put": {
                        "operationId": "putOptionalRawForm",
                        "requestBody": {
                            "required": False,
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {"type": "object"}
                                }
                            },
                        },
                        "responses": {"200": {"description": "ok"}},
                    },
                },
            },
        }
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            raw = json.dumps(spec).encode()
            (crate / "spec.json").write_bytes(raw)
            import hashlib
            (crate / "connector.yaml").write_text(yaml.safe_dump({
                "agent": {
                    "id": "sample",
                    "name": "Sample",
                    "description": "Sample.",
                    "integration_id": "sample_creds",
                    "error_prefix": "SAMPLE",
                },
                "spec": {"path": "spec.json", "sha256": hashlib.sha256(raw).hexdigest()},
                "operations": ["listMessages", "postRawForm", "putOptionalRawForm"],
            }))
            with contextlib.redirect_stdout(io.StringIO()):
                cg.fetch(crate)
            text = cg.render(crate)
            self.assertIn('rename = "DateSent<"', text)
            self.assertIn('rename = "DateSent>"', text)
            self.assertIn('.query_opt("DateSent<",', text)
            self.assertIn('.query_opt("DateSent>",', text)
            self.assertNotIn("&lt;", text)
            self.assertNotIn("&gt;", text)
            self.assertIn('request.form(&self.body, "SAMPLE")', text)
            self.assertIn('request.form_opt(&self.body, "SAMPLE")', text)


class FormBodyAndEndpointUnitTest(unittest.TestCase):
    def test_load_spec_decodes_json_utf16_surrogate_pairs(self):
        surrogate_json = b'{"openapi": "3.0.1", "info": {"title": "Hi \\uD83D\\uDE00", "version": "1"}, "paths": {}}'
        loaded = cg.load_spec(surrogate_json)
        self.assertEqual(loaded["info"]["title"], "Hi \U0001f600")

    def test_same_named_endpoint_cannot_span_different_hosts(self):
        one = {"openapi": "3.0.1", "info": {"title": "A", "version": "1"},
               "servers": [{"url": "https://a.example.com"}],
               "paths": {"/a": {"get": {"operationId": "getA", "responses": {"200": {"description": "ok"}}}}}}
        two = {"openapi": "3.0.1", "info": {"title": "B", "version": "1"},
               "servers": [{"url": "https://b.example.com"}],
               "paths": {"/b": {"get": {"operationId": "getB", "responses": {"200": {"description": "ok"}}}}}}
        with self.assertRaises(SystemExit) as raised:
            cg.slice_specs(
                [
                    ({"name": "One", "endpoint": "shared", "operations": ["getA"]}, one),
                    ({"name": "Two", "endpoint": "shared", "operations": ["getB"]}, two),
                ],
                {"agent": {"id": "s", "name": "S", "description": "S", "integration_id": "s", "error_prefix": "S"}},
            )
        self.assertIn("different hosts for endpoint `shared`", str(raised.exception))

    def test_check_endpoint_rejects_invalid_identifiers(self):
        for bad in ("", "bad/name", "has space", "bad.dot", 123):
            with self.assertRaises(SystemExit):
                cg.check_endpoint(bad)

    def test_shared_form_request_body_does_not_alias_across_operations(self):
        shared_body = {
            "content": {
                "application/x-www-form-urlencoded": {
                    "schema": {
                        "type": "object",
                        "properties": {"To": {"type": "string"}},
                    }
                }
            }
        }
        spec = {
            "openapi": "3.0.1",
            "info": {"title": "Shared", "version": "1"},
            "paths": {
                "/a": {"post": {"operationId": "opA", "requestBody": {"$ref": "#/components/requestBodies/Shared"}, "responses": {"200": {"description": "ok"}}}},
                "/b": {"post": {"operationId": "opB", "requestBody": {"$ref": "#/components/requestBodies/Shared"}, "responses": {"200": {"description": "ok"}}}},
            },
            "components": {"requestBodies": {"Shared": shared_body}},
        }
        sliced = cg.slice_spec(spec, ["opA", "opB"])
        media_a = operation(sliced, "opA")["requestBody"]["content"]["application/x-www-form-urlencoded"]
        media_b = operation(sliced, "opB")["requestBody"]["content"]["application/x-www-form-urlencoded"]
        self.assertIsNot(media_a, media_b)
        self.assertIsNot(media_a["schema"], shared_body["content"]["application/x-www-form-urlencoded"]["schema"])

    def test_drift_detects_connection_path_prefix_changes(self):
        import hashlib

        spec_a = {
            "openapi": "3.0.1",
            "info": {"title": "Core", "version": "1"},
            "servers": [{"url": "https://api.example.com"}],
            "paths": {
                "/v1/Accounts/{AccountSid}/Messages.json": {
                    "get": {
                        "operationId": "listMessages",
                        "parameters": [
                            {"name": "AccountSid", "in": "path", "required": True, "schema": {"type": "string"}},
                        ],
                        "responses": {"200": {"description": "ok"}},
                    }
                }
            },
        }
        spec_b = {
            "openapi": "3.0.1",
            "info": {"title": "Aux", "version": "1"},
            "servers": [{"url": "https://aux.example.com"}],
            "paths": {
                "/v2/Items/{ItemId}": {
                    "get": {
                        "operationId": "getItem",
                        "parameters": [
                            {"name": "ItemId", "in": "path", "required": True, "schema": {"type": "string"}},
                        ],
                        "responses": {"200": {"description": "ok"}},
                    }
                }
            },
        }
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            raw_a = json.dumps(spec_a).encode()
            raw_b = json.dumps(spec_b).encode()
            (crate / "a.json").write_bytes(raw_a)
            (crate / "b.json").write_bytes(raw_b)
            base_config = {
                "agent": {
                    "id": "sample",
                    "name": "Sample",
                    "description": "Sample.",
                    "integration_id": "sample_creds",
                    "error_prefix": "SAMPLE",
                },
                "specs": [
                    {
                        "name": "Core",
                        "path": "a.json",
                        "sha256": hashlib.sha256(raw_a).hexdigest(),
                        "connection_path_prefix": "/v1/Accounts/{AccountSid}",
                        "operations": ["listMessages"],
                    },
                    {
                        "name": "Aux",
                        "path": "b.json",
                        "sha256": hashlib.sha256(raw_b).hexdigest(),
                        "endpoint": "aux",
                        "operations": ["getItem"],
                    },
                ],
            }
            (crate / "connector.yaml").write_text(yaml.safe_dump(base_config))
            with contextlib.redirect_stdout(io.StringIO()):
                cg.fetch(crate)
            self.assertEqual(cg.drift(crate), [])

            # Editing a spec's connection_path_prefix without `fetch` is caught.
            edited = copy.deepcopy(base_config)
            edited["specs"][0]["connection_path_prefix"] = "/v2/Accounts/{AccountSid}"
            (crate / "connector.yaml").write_text(yaml.safe_dump(edited))
            self.assertTrue(any("connection_path_prefix" in p for p in cg.drift(crate)))

            # Removing a spec's connection_path_prefix without `fetch` is caught.
            removed = copy.deepcopy(base_config)
            del removed["specs"][0]["connection_path_prefix"]
            (crate / "connector.yaml").write_text(yaml.safe_dump(removed))
            self.assertTrue(any("connection_path_prefix" in p for p in cg.drift(crate)))

            # Adding a connection_path_prefix to another spec without `fetch` is caught.
            added = copy.deepcopy(base_config)
            added["specs"][1]["connection_path_prefix"] = "/v2/Items/{ItemId}"
            (crate / "connector.yaml").write_text(yaml.safe_dump(added))
            self.assertTrue(any("connection_path_prefix" in p for p in cg.drift(crate)))

            # Adding a prefix to an older slice that lacks the extension key is also caught.
            no_prefix_cfg = copy.deepcopy(base_config)
            del no_prefix_cfg["specs"][0]["connection_path_prefix"]
            (crate / "connector.yaml").write_text(yaml.safe_dump(no_prefix_cfg))
            with contextlib.redirect_stdout(io.StringIO()):
                cg.fetch(crate)
            self.assertEqual(cg.drift(crate), [])
            (crate / "connector.yaml").write_text(yaml.safe_dump(base_config))
            self.assertTrue(any("connection_path_prefix" in p for p in cg.drift(crate)))

    def test_method_path_operation_selectors_and_per_spec_server(self):
        import hashlib

        spec_a = {
            "openapi": "3.0.1",
            "info": {"title": "Staffing", "version": "7"},
            "servers": [{"url": "https://<tenantHostname>/staffing/v7"}],
            "paths": {
                "/workers": {
                    "get": {
                        "summary": "List workers",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": {
                                        "schema": {
                                            "type": "object",
                                            "properties": {
                                                "data": {
                                                    "type": "array",
                                                    "items": {"$ref": "#/components/schemas/worker_abc"},
                                                }
                                            },
                                        }
                                    }
                                },
                            }
                        },
                    }
                }
            },
            "components": {
                "schemas": {
                    "INSTANCE_MODEL_REFERENCE": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string"},
                            "descriptor": {"type": "string"},
                        },
                    },
                    "manager_deadbeef": {
                        "description": "Primary manager of the worker.",
                        "allOf": [
                            {"$ref": "#/components/schemas/INSTANCE_MODEL_REFERENCE"},
                            {"type": "object"},
                        ],
                    },
                    "worker_abc": {
                        "type": "object",
                        "properties": {
                            "id": {"type": "string"},
                            "manager": {"$ref": "#/components/schemas/manager_deadbeef"},
                        },
                    },
                }
            },
        }
        spec_b = {
            "openapi": "3.0.1",
            "info": {"title": "WQL", "version": "1"},
            "servers": [{"url": "https://<tenantHostname>/wql/v1"}],
            "paths": {
                "/dataSources": {
                    "get": {
                        "summary": "List data sources",
                        "responses": {"200": {"description": "ok"}},
                    }
                }
            },
        }
        with tempfile.TemporaryDirectory() as tmp:
            crate = Path(tmp)
            raw_a = json.dumps(spec_a).encode()
            raw_b = json.dumps(spec_b).encode()
            (crate / "a.json").write_bytes(raw_a)
            (crate / "b.json").write_bytes(raw_b)
            cfg = {
                "agent": {
                    "id": "sample",
                    "name": "Sample",
                    "description": "Sample.",
                    "integration_id": "sample_creds",
                    "error_prefix": "SAMPLE",
                },
                "collapse_schema_aliases": True,
                "model_names": {
                    "INSTANCE_MODEL_REFERENCE": "InstanceRef",
                    "worker_abc": "Worker",
                },
                "specs": [
                    {
                        "name": "Staffing",
                        "path": "a.json",
                        "sha256": hashlib.sha256(raw_a).hexdigest(),
                        "server": "https://api.example.com/staffing/v7",
                        "operations": [
                            {"id": "listWorkers", "method": "GET", "path": "/workers"},
                        ],
                    },
                    {
                        "name": "Wql",
                        "path": "b.json",
                        "sha256": hashlib.sha256(raw_b).hexdigest(),
                        "server": "https://api.example.com/wql/v1",
                        "operations": [
                            {"id": "listDataSources", "method": "GET", "path": "/dataSources"},
                        ],
                    },
                ],
            }
            (crate / "connector.yaml").write_text(yaml.safe_dump(cfg))
            with contextlib.redirect_stdout(io.StringIO()):
                cg.fetch(crate)
            self.assertEqual(cg.drift(crate), [])
            sliced = json.loads((crate / "spec.slice.json").read_text())
            self.assertEqual(sliced["servers"], [{"url": "https://api.example.com"}])
            self.assertIn("/staffing/v7/workers", sliced["paths"])
            self.assertIn("/wql/v1/dataSources", sliced["paths"])
            self.assertEqual(
                sliced["paths"]["/staffing/v7/workers"]["get"]["operationId"], "listWorkers"
            )
            # Object alias `manager_deadbeef` collapsed into `InstanceRef` while keeping description.
            schemas = sliced["components"]["schemas"]
            self.assertNotIn("manager_deadbeef", schemas)
            self.assertIn("InstanceRef", schemas)
            manager_prop = schemas["Worker"]["properties"]["manager"]
            self.assertEqual(manager_prop["description"], "Primary manager of the worker.")
            self.assertEqual(
                manager_prop["allOf"], [{"$ref": "#/components/schemas/InstanceRef"}]
            )

            # Changing path in connector.yaml without re-fetching is detected as drift.
            edited = copy.deepcopy(cfg)
            edited["specs"][0]["operations"][0]["path"] = "/people"
            (crate / "connector.yaml").write_text(yaml.safe_dump(edited))
            self.assertTrue(any("selector" in p for p in cg.drift(crate)))

    def test_method_path_selector_rejects_errors(self):
        spec = {
            "openapi": "3.0.1",
            "info": {"title": "T", "version": "1"},
            "paths": {
                "/named": {"get": {"operationId": "existingOp", "responses": {"200": {"description": "ok"}}}},
                "/unnamed": {"get": {"responses": {"200": {"description": "ok"}}}},
            },
        }
        # Existing different operationId must not be silently overridden.
        with self.assertRaises(SystemExit):
            cg.slice_spec(spec, [{"id": "renamedOp", "method": "GET", "path": "/named"}])
        # Missing path is refused.
        with self.assertRaises(SystemExit):
            cg.slice_spec(spec, [{"id": "missingOp", "method": "GET", "path": "/missing"}])
        # Stale collapse_schema_aliases flag is refused when no aliases exist.
        with self.assertRaises(SystemExit):
            cg.slice_spec(
                spec,
                [{"id": "getUnnamed", "method": "GET", "path": "/unnamed"}],
                collapse_schema_aliases=True,
            )

    def test_path_parameters_win_handles_allof_and_case_insensitive_names(self):
        spec = {
            "openapi": "3.0.1",
            "info": {"title": "T", "version": "1"},
            "paths": {
                "/steps/{ID}/approve": {
                    "post": {
                        "operationId": "approveStep",
                        "parameters": [
                            {"name": "ID", "in": "path", "required": True, "schema": {"type": "string"}},
                        ],
                        "requestBody": {
                            "content": {
                                "application/json": {
                                    "schema": {"$ref": "#/components/schemas/StepApprove"}
                                }
                            }
                        },
                        "responses": {
                            "201": {
                                "description": "ok",
                                "content": {
                                    "application/json": {
                                        "schema": {"$ref": "#/components/schemas/StepApprove"}
                                    }
                                },
                            }
                        },
                    }
                }
            },
            "components": {
                "schemas": {
                    "StepApprove": {
                        "allOf": [
                            {
                                "type": "object",
                                "properties": {
                                    "id": {"type": "string"},
                                    "comment": {"type": "string"},
                                },
                                "required": ["id"],
                            }
                        ]
                    }
                }
            },
        }
        sliced = cg.slice_spec(spec, ["approveStep"], path_parameters_win=True)
        body_schema = sliced["components"]["schemas"]["ApproveStepBody"]
        # Body copy drops `id` (colliding with path `{ID}`), while response schema keeps `id`.
        body_props = (
            body_schema["allOf"][0]["properties"]
            if "allOf" in body_schema
            else body_schema["properties"]
        )
        self.assertNotIn("id", body_props)
        self.assertIn("comment", body_props)
        self.assertNotIn("required", body_schema)
        resp_schema = sliced["components"]["schemas"]["StepApprove"]
        resp_props = (
            resp_schema["allOf"][0]["properties"]
            if "allOf" in resp_schema
            else resp_schema["properties"]
        )
        self.assertIn("id", resp_props)

    def test_retype_fields_reaches_allof_properties(self):
        sliced = {
            "components": {
                "schemas": {
                    "Balance": {
                        "allOf": [
                            {
                                "type": "object",
                                "properties": {
                                    "quantity": {
                                        "type": "number",
                                        "format": "double",
                                        "description": "Decimal balance.",
                                    },
                                    "nested": {
                                        "allOf": [
                                            {
                                                "type": "object",
                                                "properties": {
                                                    "score": {"type": "integer", "description": "Score."},
                                                },
                                            }
                                        ]
                                    },
                                },
                            }
                        ]
                    }
                }
            }
        }
        cg.retype_fields(sliced, {"Balance": {"quantity": {}}, "Balance.nested": {"score": "string"}})
        qty = sliced["components"]["schemas"]["Balance"]["allOf"][0]["properties"]["quantity"]
        self.assertEqual(qty, {"description": "Decimal balance."})
        score = sliced["components"]["schemas"]["Balance"]["allOf"][0]["properties"]["nested"]["allOf"][0]["properties"]["score"]
        self.assertEqual(score, {"description": "Score.", "type": "string"})

    def test_collapse_object_aliases_preserves_behavioral_modifiers(self):
        sliced = {
            "paths": {
                "/items": {
                    "get": {
                        "operationId": "listItems",
                        "responses": {
                            "200": {
                                "description": "ok",
                                "content": {
                                    "application/json": {
                                        "schema": {"$ref": "#/components/schemas/Holder"}
                                    }
                                },
                            }
                        },
                    }
                }
            },
            "components": {
                "schemas": {
                    "Ref": {
                        "type": "object",
                        "properties": {"id": {"type": "string"}},
                    },
                    "PlainAlias": {
                        "description": "Plain wrapper description.",
                        "allOf": [{"$ref": "#/components/schemas/Ref"}, {"type": "object"}],
                    },
                    "ReadOnlyAlias": {
                        "readOnly": True,
                        "allOf": [{"$ref": "#/components/schemas/Ref"}, {"type": "object"}],
                    },
                    "NullableAlias": {
                        "nullable": True,
                        "allOf": [{"$ref": "#/components/schemas/Ref"}, {"type": "object"}],
                    },
                    "Holder": {
                        "type": "object",
                        "properties": {
                            "plain": {"$ref": "#/components/schemas/PlainAlias"},
                            "ro": {"$ref": "#/components/schemas/ReadOnlyAlias"},
                            "opt": {"$ref": "#/components/schemas/NullableAlias"},
                        },
                    },
                }
            },
        }
        collapsed = cg.collapse_object_aliases(sliced)
        self.assertEqual(collapsed, {"PlainAlias"})
        props = sliced["components"]["schemas"]["Holder"]["properties"]
        self.assertEqual(
            props["plain"],
            {"$ref": "#/components/schemas/Ref", "description": "Plain wrapper description."},
        )
        self.assertEqual(props["ro"], {"$ref": "#/components/schemas/ReadOnlyAlias"})
        self.assertEqual(props["opt"], {"$ref": "#/components/schemas/NullableAlias"})


if __name__ == "__main__":
    unittest.main()
