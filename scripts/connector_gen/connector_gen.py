#!/usr/bin/env python3
"""Generate an agent crate's `src/generated.rs` from the vendor's OpenAPI spec,
from its GraphQL schema and the crate's operations (`graphql_source.py`), or
from the REST index a WordPress site serves (`wordpress_source.py`).

Every generated agent crate carries a `connector.yaml` (see README.md). Commands,
where CRATE is an agent crate directory such as
`crates/agents/runtara-agent-pipedrive`:

    fetch CRATE       download the spec (or specs, or the GraphQL schema), verify
                      each sha256, and write `spec.slice.json` plus
                      `tests/fixtures/<operationId>.json`
    generate CRATE    render `src/generated.rs` from `spec.slice.json`
    check CRATE...    fail when `src/generated.rs`, the fixtures, the operation
                      list or a GraphQL operation no longer match `spec.slice.json`
"""

import argparse
import copy
import difflib
import hashlib
import html.parser
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import urllib.parse
import urllib.request
from pathlib import Path

import yaml

HTTP_METHODS = {"get", "put", "post", "delete", "patch", "head", "options", "trace"}
TOOL_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOL_DIR.parent.parent
TEMPLATE_DIR = TOOL_DIR / "templates"

# The stock Rust generator maps these to chrono/uuid types the agents don't
# depend on; strings keep the wire value unchanged. A `number` of `format:
# float` would be an `f32`, which reads Shopware's amount 2396.8 as
# 2396.800048828125: a vendor's amounts would change on the way through.
TYPE_MAPPINGS = {
    "UUID": "String",
    "URI": "String",
    "date": "String",
    "DateTime": "String",
    "file": "Value",
    "binary": "Value",
    "float": "f64",
}

# Types the generated file defines or imports. A schema whose generated name
# is one of these (or `<OperationId>Input`) would collide with them.
RESERVED_TYPE_NAMES = {
    "AgentError", "Box", "CapabilityInput", "CapabilityOutput", "Deserialize",
    "HashMap", "Option", "RawConnection", "Result", "Serialize", "String",
    "Value", "Vec",
}

# Keys whose values are data (payload examples, defaults, enum values), not schema.
DATA_KEYS = ("example", "examples", "default", "enum")

# Keys that say how a schema reads, not which values it allows.
ANNOTATIONS = ("description", "title", "summary", "example", "examples", "default", "deprecated", "externalDocs")

# Keys whose values map names to schemas (`properties`) or status codes to
# responses (`responses`), whatever the names are: a response coded `default`
# is an error response, not data.
NAME_MAPS = ("properties", "responses")


# On a parameter or a body field: the step input's name, when the wire name
# cannot be it (the platform owns that name, or it reads badly, as `status[]`).
INPUT_NAME = "x-runtara-input-name"
# Set by `fetch` on a free-form `deepObject` query parameter.
FREE_FORM_QUERY = "x-runtara-free-form-query"
# The input name is also the generated Rust field's name.
RUST_KEYWORDS = frozenset("""as async await break const continue crate dyn else enum extern false fn for if
    impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe
    use where while""".split())
# Inputs the platform sets on every call.
PLATFORM_INPUTS = ("connection_id", "_connection")


def load_config(crate: Path) -> dict:
    with open(crate / "connector.yaml") as f:
        return yaml.safe_load(f)


def spec_sources(config: dict) -> list:
    """The specs a connector is generated from, each with its operations: the
    `specs:` list (an API the vendor publishes as several specs, one per
    product), or the single `spec:` with the top-level `operations:`. A GraphQL
    API (`graphql:`) has one source, its schema."""
    if "graphql" in config:
        return [{**(config["graphql"].get("schema") or {}), "operations": config["operations"]}]
    if "specs" in config:
        return config["specs"]
    return [{**config["spec"], "operations": config["operations"]}]


def operation_entry(entry) -> tuple:
    """One `operations:` entry: either a vendor `operationId` string, or a
    `{id, method, path}` mapping for OpenAPI specs whose operations omit
    `operationId`. Returns `(operation_id, (method, path) | None)`."""
    if isinstance(entry, str):
        return entry, None
    if isinstance(entry, dict) and set(entry) == {"id", "method", "path"}:
        op_id = entry["id"]
        method = entry["method"]
        path = entry["path"]
        if (isinstance(op_id, str) and OPERATION_NAME.fullmatch(op_id)
                and isinstance(method, str) and method.lower() in HTTP_METHODS
                and isinstance(path, str) and path.startswith("/")):
            return op_id, (method.lower(), path)
    sys.exit(
        f"operations entry {entry!r} must be an operationId string or "
        "`{id: camelCaseName, method: GET|POST|..., path: /...}`"
    )


def operation_ids(config: dict) -> list:
    return [operation_entry(op)[0] for source in spec_sources(config) for op in source["operations"]]


# ---------------------------------------------------------------------------
# fetch
# ---------------------------------------------------------------------------


class SpecLoader(yaml.SafeLoader):
    """YAML 1.1 reads `yes`/`no`/`on`/`off` as booleans, unquoted dates as
    dates and a bare `=` as its "value" tag, which PyYAML cannot even load;
    OpenAPI (YAML 1.2 / JSON) means strings by all of them."""


SpecLoader.yaml_implicit_resolvers = {
    first: [
        (tag, regexp) for tag, regexp in resolvers
        if tag not in ("tag:yaml.org,2002:bool", "tag:yaml.org,2002:timestamp", "tag:yaml.org,2002:value")
    ]
    for first, resolvers in yaml.SafeLoader.yaml_implicit_resolvers.items()
}
SpecLoader.add_implicit_resolver(
    "tag:yaml.org,2002:bool",
    re.compile(r"^(?:true|True|TRUE|false|False|FALSE)$"),
    list("tTfF"),
)


def stringify_keys(node):
    """Unquoted response codes (`200:`) load as integers; OpenAPI keys are strings."""
    if isinstance(node, dict):
        return {str(key): stringify_keys(value) for key, value in node.items()}
    if isinstance(node, list):
        return [stringify_keys(value) for value in node]
    return node


# YAML 1.2 allows a tab as separating whitespace, so a vendor's `default: <tab>`
# is valid, but PyYAML cannot even scan it. Trailing whitespace means nothing.
TRAILING_TABS = re.compile(r"[ \t]*\t[ \t]*(?=\r?$)", re.MULTILINE)


def load_spec(raw) -> dict:
    if isinstance(raw, bytes):
        raw = raw.decode("utf-8-sig")
    # Parse JSON specs with `json.loads`: it is faster and decodes UTF-16
    # surrogate pairs (`\uD83D\uDE00`) properly, whereas PyYAML leaves them as
    # lone surrogates that fail UTF-8 encoding on write.
    if raw.lstrip().startswith("{"):
        try:
            return json.loads(raw)
        except json.JSONDecodeError:
            pass
    return stringify_keys(yaml.load(TRAILING_TABS.sub("", raw), Loader=SpecLoader))


# ---------------------------------------------------------------------------
# Swagger 2.0
# ---------------------------------------------------------------------------

# Where Swagger 2.0 keeps what OpenAPI 3 keeps under `components`.
SWAGGER_REFS = {
    "#/definitions/": "#/components/schemas/",
    "#/parameters/": "#/components/parameters/",
    "#/responses/": "#/components/responses/",
}

# The keys of a Swagger 2.0 parameter (or items object) that describe its
# value: OpenAPI 3 moves them into the parameter's `schema`.
PARAMETER_SCHEMA_KEYS = (
    "type", "format", "items", "enum", "default", "maximum", "minimum", "exclusiveMaximum",
    "exclusiveMinimum", "maxLength", "minLength", "pattern", "maxItems", "minItems",
    "uniqueItems", "multipleOf",
)

OAUTH2_FLOWS = {
    "implicit": "implicit", "password": "password",
    "application": "clientCredentials", "accessCode": "authorizationCode",
}


def is_swagger2(spec: dict) -> bool:
    return str(spec.get("swagger", "")).startswith("2.")


def convert_swagger2(spec: dict) -> dict:
    """The OpenAPI 3.0 form of a Swagger 2.0 spec (Slack publishes only one).

    `formData` parameters become a request body offered in every media type
    the operation `consumes`, so an API that also takes JSON keeps it (while
    `check_operation` accepts `application/x-www-form-urlencoded` and refuses
    multipart file uploads)."""
    spec = copy.deepcopy(spec)
    rewrite_swagger_refs(spec)
    converted = {"openapi": "3.0.3", "info": spec.get("info") or {}}
    if spec.get("host") or spec.get("basePath"):
        schemes = spec.get("schemes") or ["https"]
        scheme = "https" if "https" in schemes else schemes[0]
        host = f"{scheme}://{spec['host']}" if spec.get("host") else ""
        converted["servers"] = [{"url": host + (spec.get("basePath") or "").rstrip("/")}]
    consumes, produces = spec.get("consumes"), spec.get("produces")
    shared_parameters = spec.get("parameters") or {}
    shared_responses = spec.get("responses") or {}

    paths = {}
    for path, item in (spec.get("paths") or {}).items():
        shared = [deref_swagger(spec, p) for p in item.get("parameters") or []]
        paths[path] = {}
        for method, op in item.items():
            if method not in HTTP_METHODS:
                continue
            paths[path][method] = convert_operation(spec, op, shared, consumes, produces)
    converted["paths"] = paths

    components = {}
    if spec.get("definitions"):
        components["schemas"] = spec["definitions"]
    plain = {name: p for name, p in shared_parameters.items() if p.get("in") not in ("body", "formData")}
    if plain:
        components["parameters"] = {name: convert_parameter(p) for name, p in plain.items()}
    if shared_responses:
        components["responses"] = {name: convert_response(r, produces or ["application/json"])
                                   for name, r in shared_responses.items()}
    if spec.get("securityDefinitions"):
        components["securitySchemes"] = {
            name: convert_security_scheme(scheme) for name, scheme in spec["securityDefinitions"].items()}
    converted["components"] = components
    for key in ("security", "tags", "externalDocs"):
        if key in spec:
            converted[key] = spec[key]
    convert_schemas(converted)
    return converted


def rewrite_swagger_refs(node) -> None:
    """`#/definitions/Deal` -> `#/components/schemas/Deal`, and so on, outside data."""
    if isinstance(node, list):
        for value in node:
            rewrite_swagger_refs(value)
    elif isinstance(node, dict):
        ref = node.get("$ref")
        if isinstance(ref, str):
            for old, new in SWAGGER_REFS.items():
                if ref.startswith(old):
                    node["$ref"] = new + ref[len(old):]
        for key, value in node.items():
            if key in NAME_MAPS and isinstance(value, dict):
                rewrite_swagger_refs(list(value.values()))
            elif key not in DATA_KEYS:
                rewrite_swagger_refs(value)


def deref_swagger(spec: dict, node: dict) -> dict:
    """A parameter or response `$ref`, already rewritten to `#/components/…`,
    read from where Swagger 2.0 keeps it."""
    ref = node.get("$ref")
    if not isinstance(ref, str):
        return node
    for old, new in SWAGGER_REFS.items():
        if ref.startswith(new):
            return resolve(spec, old + ref[len(new):])
    return node


def convert_operation(spec: dict, source: dict, shared: list, consumes, produces) -> dict:
    op = {key: value for key, value in source.items()
          if key not in ("consumes", "produces", "schemes", "parameters")}
    consumes = source.get("consumes") or consumes
    produces = source.get("produces") or produces or ["application/json"]
    parameters = {(p["name"], p["in"]): p for p in shared}
    # An operation's own parameter overrides a path-level one of the same name and location.
    for parameter in source.get("parameters") or []:
        parameter = deref_swagger(spec, parameter)
        parameters[(parameter["name"], parameter["in"])] = parameter

    plain, form, body = [], [], None
    for parameter in parameters.values():
        if parameter["in"] == "body":
            body = parameter
        elif parameter["in"] == "formData":
            form.append(parameter)
        else:
            plain.append(convert_parameter(parameter))
    if plain:
        op["parameters"] = plain
    if body is not None:
        op["requestBody"] = {
            **({"description": body["description"]} if body.get("description") else {}),
            "content": {media: {"schema": body.get("schema") or {}} for media in consumes or ["application/json"]},
            **({"required": True} if body.get("required") else {}),
        }
    elif form:
        files = any(p.get("type") == "file" for p in form)
        media_types = consumes or ["multipart/form-data" if files else "application/x-www-form-urlencoded"]
        schema = {"type": "object", "properties": {p["name"]: parameter_schema(p, described=True) for p in form}}
        required = [p["name"] for p in form if p.get("required")]
        if required:
            schema["required"] = required
        op["requestBody"] = {
            "content": {media: {"schema": copy.deepcopy(schema)} for media in media_types},
            **({"required": True} if required else {}),
        }
    op["responses"] = {
        code: convert_response(deref_swagger(spec, response), produces)
        for code, response in (op.get("responses") or {}).items()
    }
    return op


def parameter_schema(parameter: dict, described: bool = False) -> dict:
    """The schema of a Swagger 2.0 parameter or items object."""
    schema = {key: copy.deepcopy(parameter[key]) for key in PARAMETER_SCHEMA_KEYS if key in parameter}
    if isinstance(schema.get("items"), dict):
        schema["items"] = parameter_schema(schema["items"])
    if schema.get("type") == "file":
        schema = {"type": "string", "format": "binary"}
    if described and parameter.get("description"):
        schema["description"] = parameter["description"]
    return schema


def convert_parameter(parameter: dict) -> dict:
    converted = {key: parameter[key] for key in ("name", "in", "description", "required") if key in parameter}
    # Vendor extensions, `x-runtara-input-name` among them, stay on the parameter.
    converted.update({key: value for key, value in parameter.items() if key.startswith("x-")})
    converted["schema"] = parameter_schema(parameter)
    if converted["schema"].get("type") == "array" and parameter["in"] == "query":
        # Swagger 2.0 sends arrays comma-separated unless told otherwise.
        style = {"csv": ("form", False), "multi": ("form", True), "ssv": ("spaceDelimited", False),
                 "pipes": ("pipeDelimited", False)}.get(parameter.get("collectionFormat", "csv"))
        if style is None:
            sys.exit(f"parameter `{parameter['name']}`: collectionFormat "
                     f"`{parameter['collectionFormat']}` has no OpenAPI 3 equivalent")
        converted["style"], converted["explode"] = style
    return converted


def convert_response(response: dict, produces: list) -> dict:
    converted = {"description": response.get("description") or ""}
    if "schema" in response:
        converted["content"] = {media: {"schema": copy.deepcopy(response["schema"])} for media in produces}
    for media, example in (response.get("examples") or {}).items():
        converted.setdefault("content", {}).setdefault(media, {})["example"] = example
    if response.get("headers"):
        converted["headers"] = {
            name: {**({"description": h["description"]} if h.get("description") else {}),
                   "schema": parameter_schema(h)}
            for name, h in response["headers"].items()
        }
    return converted


def convert_security_scheme(scheme: dict) -> dict:
    if scheme.get("type") == "basic":
        return {"type": "http", "scheme": "basic", **{k: v for k, v in scheme.items() if k == "description"}}
    if scheme.get("type") != "oauth2":
        return scheme
    flow = {key: scheme[key] for key in ("authorizationUrl", "tokenUrl") if key in scheme}
    flow["scopes"] = scheme.get("scopes") or {}
    return {"type": "oauth2", **{k: v for k, v in scheme.items() if k == "description"},
            "flows": {OAUTH2_FLOWS.get(scheme.get("flow"), scheme.get("flow")): flow}}


def convert_schemas(spec: dict) -> None:
    """Schema keywords Swagger 2.0 spells differently: `x-nullable`, `type:
    file` and a string `discriminator`."""
    def visit(node):
        if "x-nullable" in node:
            node["nullable"] = bool(node.pop("x-nullable"))
        if node.get("type") == "file":
            node["type"], node["format"] = "string", "binary"
        if isinstance(node.get("discriminator"), str):
            node["discriminator"] = {"propertyName": node["discriminator"]}

    walk_schema(spec, visit)


def walk_schema(node, visit):
    """Call `visit` on every mapping under `node`, skipping data such as examples.
    A `properties` or `responses` map is walked whatever its names are."""
    if isinstance(node, list):
        for value in node:
            walk_schema(value, visit)
    elif isinstance(node, dict):
        visit(node)
        for key, value in node.items():
            if key in NAME_MAPS and isinstance(value, dict):
                for prop in value.values():
                    walk_schema(prop, visit)
            elif key not in DATA_KEYS:
                walk_schema(value, visit)


def component_ref(ref: str) -> str:
    """`#/components/schemas/Deal/properties/status` -> `#/components/schemas/Deal`."""
    return "/".join(ref.split("/")[:4])


def refs_in(node, found):
    def visit(n):
        ref = n.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/components/"):
            found.add(component_ref(ref))

    walk_schema(node, visit)


def resolve(spec, ref):
    node = spec
    for part in ref[2:].split("/"):
        node = node[part.replace("~1", "/").replace("~0", "~")]
    return node


def deref(spec, node):
    while isinstance(node, dict) and isinstance(node.get("$ref"), str):
        node = resolve(spec, node["$ref"])
    return node


def is_json(media_type: str) -> bool:
    return media_type.split(";")[0].strip().endswith("json")


def is_form(media_type: str) -> bool:
    return media_type.split(";")[0].strip().lower() == "application/x-www-form-urlencoded"


def model_name(name: str) -> str:
    """Approximates openapi-generator's Rust model name: `deal_status` -> `DealStatus`."""
    return "".join(word[:1].upper() + word[1:] for word in re.split(r"[^A-Za-z0-9]+", name) if word)


def clean_text(text: str) -> str:
    """Text goes into `r##"…"##` literals, which `"#` would end early."""
    return text.replace('"#', '" #')


# What a step's one plain sentence for people (`summary`) must not hold: code,
# markup, links, field or type names, protocol words and ids. A description
# that is plain already needs no summary beside it.
JARGON = re.compile(
    r"`|<|>|\{|\}|\[|\]|https?:|\||\*|#|\s\s|\b[a-z0-9]+_[a-z0-9_]+\b|\b(?!eBay\b|iPhone\b|iOS\b)[a-z]+[A-Z][A-Za-z]*\b"
    r"|\b(?:GET|POST|PUT|PATCH|DELETE)\b|\b(?:API|JSON|base64|ID|id|ids|endpoint|request|requires|parameters?)\b"
    r"|\b(?:compact|specified|metadata|asynchronous|pagination|paginated|query|URLs?|HTTPS?|Collection"
    r"|resolved|object|payload|representation|tenant|resource|instance|entity|entities|operations?|and/or)\b"
)
NOT_A_SUMMARY = ("This method", "This endpoint", "This API", "This call", "This operation", "Use this",
                 "Note", "Deprecated", "Required", "Optional", "If ", "When ", "Internal", "Beta", "Field ",
                 "Patch ", "Toggle ", "Listing ", "Perform ", "Retrieve ", "Creates ", "Updates ")


def plain(text: str) -> bool:
    """Whether `text` is one plain sentence a person reads without the API's docs."""
    text = text.strip()
    return (12 <= len(text) <= 110 and "\n" not in text and text[:1].isupper()
            and not text.startswith(NOT_A_SUMMARY) and not JARGON.search(text))


def first_sentence(description: str) -> str:
    """The description's first sentence, without a leading scope note and with
    a link's text in place of the link."""
    text = re.sub(r"^Required scopes?:\s*(?:`[^`]*`[\s,]*)+", "", description.strip()).strip()
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", text)
    text = text.split("\n\n")[0].split("\n")[0].strip()
    text = re.sub(r"\b(?:e\.g|i\.e|etc|vs)\.", lambda m: m.group(0).replace(".", "\0"), text)
    match = re.match(r"(.+?[.!?])(?:\s|$)", text)
    sentence = (match.group(1) if match else text).replace("\0", ".").strip()
    return sentence if sentence.endswith((".", "!", "?")) else sentence + "."


def plain_summary(label: str, description: str, written=None):
    """A step's `summary`: the connector's own (`summaries:`; empty for none),
    else, where the description is not plain, its first sentence when that is
    and says more than the label. `None` where the description serves."""
    if written is not None:
        return clean_text(written.strip()) or None
    description = (description or "").strip()
    if not description or plain(description):
        return None
    sentence = first_sentence(description)
    if not plain(sentence) or sentence.rstrip(".").lower() == label.strip().rstrip(".").lower():
        return None
    return clean_text(sentence)


def plain_summaries(spec: dict, written: dict) -> bool:
    """Set each operation's `x-runtara-plain` from `plain_summary`. Returns
    whether any was set. A `summaries:` key naming no operation is an error."""
    names, changed = set(), False
    for item in spec.get("paths", {}).values():
        for method, op in item.items():
            if method not in HTTP_METHODS or not isinstance(op, dict):
                continue
            name = op.get("operationId")
            names.add(name)
            summary = plain_summary(op.get("x-runtara-summary") or "", op.get("description") or "",
                                    written.get(name))
            if summary:
                op["x-runtara-plain"] = summary
                changed = True
    unknown = sorted(set(written) - names)
    if unknown:
        sys.exit(f"summaries {unknown} name no operation")
    return changed


class PlainText(html.parser.HTMLParser):
    """The text of an HTML description as the step editor shows it: line
    breaks for `<br>`, paragraphs and list items, backticks for `<code>`, a
    link's text without its (often site-relative) URL, entities decoded, and
    a `<pre>` block as it is laid out."""

    BREAKS = {"br": "\n", "p": "\n\n", "div": "\n\n", "ul": "\n\n", "ol": "\n\n", "table": "\n\n", "tr": "\n"}

    def __init__(self):
        super().__init__(convert_charrefs=True)
        # Text, and whether it is laid out already (inside a `<pre>`).
        self.parts = []
        self.pre = 0
        # `<code>` opened inside a `<pre>`, whose end tag may come after the
        # block's (eBay writes `<pre><code>…</pre></code>`).
        self.pre_code = 0

    def handle_starttag(self, tag, attrs):
        if tag == "pre":
            self.pre += 1
            self.parts.append(("\n\n", False))
        elif self.pre:
            if tag == "br":
                self.parts.append(("\n", True))
            elif tag == "code":
                self.pre_code += 1
        elif tag == "li":
            self.parts.append(("\n- ", False))
        elif tag == "code":
            self.parts.append(("`", False))
        elif tag in ("td", "th"):
            self.parts.append((" ", False))
        else:
            self.parts.append((self.BREAKS.get(tag, ""), False))

    def handle_startendtag(self, tag, attrs):
        self.handle_starttag(tag, attrs)

    def handle_endtag(self, tag):
        if tag == "pre":
            self.pre = max(0, self.pre - 1)
            self.parts.append(("\n\n", False))
        elif tag == "code" and self.pre_code:
            self.pre_code -= 1
        elif self.pre:
            pass
        elif tag == "code":
            self.parts.append(("`", False))
        elif tag in ("p", "div", "ul", "ol", "table"):
            self.parts.append(("\n\n", False))

    def handle_data(self, data):
        if self.pre:
            self.parts.append((data, True))
        else:
            self.parts.append((re.sub(r"\s+", " ", data), False))

    def text(self) -> str:
        # A `<pre>` block keeps its lines and indentation: it stands in as a
        # token while the rest is tidied, then goes back.
        blocks, flowing = [], []
        for text, laid_out in self.parts:
            if laid_out:
                if flowing and flowing[-1].startswith("\0"):
                    blocks[-1] += text
                    continue
                blocks.append(text)
                flowing.append(f"\0{len(blocks) - 1}\0")
            else:
                flowing.append(text)
        lines = [line.strip() for line in "".join(flowing).split("\n")]
        text = re.sub(r"\n{3,}", "\n\n", "\n".join(lines)).strip()
        return re.sub(r"\0(\d+)\0", lambda m: blocks[int(m.group(1))].strip("\n").rstrip(), text)


# What `<` may start in a description: an HTML element. Anything else (eBay's
# `<start>` placeholder, a description that begins `<This type…`) is text.
HTML_TAGS = ("a", "abbr", "b", "blockquote", "br", "code", "dd", "div", "dl", "dt", "em", "h1",
             "h2", "h3", "h4", "h5", "h6", "hr", "i", "img", "li", "ol", "p", "pre", "small",
             "span", "strong", "sub", "sup", "table", "tbody", "td", "th", "thead", "tr", "u", "ul")
NOT_A_TAG = re.compile(r"<(?!/?(?:%s)\b)(?!!--)" % "|".join(HTML_TAGS), re.IGNORECASE)


def plain_text(text: str) -> str:
    parser = PlainText()
    parser.feed(NOT_A_TAG.sub("&lt;", text))
    parser.close()
    return parser.text()


def plain_descriptions(node) -> None:
    """`html_descriptions`: every description and summary in the slice, which
    the vendor writes in HTML (eBay's), as plain text. Examples, defaults and
    enums are data and keep their text."""
    if isinstance(node, list):
        for value in node:
            plain_descriptions(value)
    elif isinstance(node, dict):
        for key, value in node.items():
            if key in ("description", "summary") and isinstance(value, str):
                node[key] = plain_text(value)
            elif key == "properties" and isinstance(value, dict):
                # Names of fields, which may be `default` or `example` themselves.
                plain_descriptions(list(value.values()))
            elif key not in DATA_KEYS:
                plain_descriptions(value)


def is_scalar(schema: dict) -> bool:
    return schema.get("type") not in ("object", "array") and "properties" not in schema


def is_object(schema: dict) -> bool:
    return schema.get("type") == "object" or "properties" in schema


def is_free_form_query(parameter: dict, schema: dict) -> bool:
    """A `deepObject` query parameter whose keys are the caller's to choose, such
    as a filter on custom fields: `filter[Colour]=red&filter[Size][0]=S`."""
    return (
        parameter.get("in") == "query"
        and parameter.get("style") == "deepObject"
        and parameter.get("explode", True)
        and schema.get("type") == "object"
        and not schema.get("properties")
        and bool(schema.get("additionalProperties"))
    )


def check_parameter(spec: dict, name: str, parameter: dict) -> list:
    """The parameters `parameter` is sent as: none (an optional cookie), itself,
    or one per field of an object query parameter."""
    resolved = deref(spec, parameter)
    if resolved.get("in") == "cookie":
        if resolved.get("required"):
            sys.exit(f"{name}: required cookie parameter `{resolved['name']}` is not supported")
        print(f"note: {name}: dropped optional cookie parameter `{resolved['name']}`")
        return []
    schema = deref(spec, resolved.get("schema") or {})
    if resolved.get("in") == "query" and schema.get("type") == "array" and resolved.get("style", "form") != "form":
        # The templates send an array repeated or comma-separated, nothing else.
        sys.exit(f"{name}: array query parameter `{resolved['name']}` with style `{resolved['style']}` "
                 "is not supported")
    if resolved.get("in") == "query" and schema.get("type") == "array":
        items = deref(spec, schema.get("items") or {})
        if is_object(items):
            if any(items.get(key) for key in ("properties", "additionalProperties", "allOf", "oneOf", "anyOf")):
                sys.exit(f"{name}: array query parameter `{resolved['name']}` of objects is not supported")
            # Nothing says what the items are, and a query string only carries text.
            print(f"note: {name}: array query parameter `{resolved['name']}` declares no item fields; "
                  "sending its items as strings")
            return [{**resolved, "schema": {**schema, "items": {"type": "string"}}}]
    if is_free_form_query(resolved, schema):
        return [{**resolved, FREE_FORM_QUERY: True}]
    if resolved.get("in") == "query" and (
        resolved.get("style") == "deepObject" or schema.get("type") == "object"
    ):
        return expand_object_parameter(spec, name, resolved, schema)
    alternatives = [deref(spec, s) for s in schema.get("oneOf") or schema.get("anyOf") or []]
    if alternatives:
        if not all(is_scalar(s) for s in alternatives):
            sys.exit(f"{name}: parameter `{resolved['name']}` has non-scalar alternatives (oneOf/anyOf)")
        # Sent as text whichever alternative the value is.
        return [{**resolved, "schema": {"type": "string"}}]
    return [parameter]


def expand_object_parameter(spec: dict, name: str, parameter: dict, schema: dict) -> list:
    """One query parameter per field of an object parameter, named as its style
    sends it: `page` with the fields `size` and `after` is `page[size]` and
    `page[after]` with `style: deepObject`, and `size` and `after` with the
    default `style: form` (exploded). Other styles are refused.

    Of a oneOf/anyOf, the alternative that declares fields is expanded, and a
    scalar alternative stays an input under the parameter's own name: Zendesk's
    `page` is a page number or a cursor object, and both are kept."""
    param = parameter["name"]
    style = parameter.get("style", "form")
    if style not in ("deepObject", "form") or not parameter.get("explode", True):
        sys.exit(f"{name}: object query parameter `{param}` with style `{style}`"
                 f"{'' if parameter.get('explode', True) else ' (explode: false)'} is not supported")

    def wire_name(field):
        return f"{param}[{field}]" if style == "deepObject" else field

    alternatives = [deref(spec, s) for s in schema.get("oneOf") or schema.get("anyOf") or [schema]]
    objects = [s for s in alternatives if s.get("properties")]
    if len(objects) != 1:
        sys.exit(f"{name}: object query parameter `{param}` ({style}) without declared fields is not supported")
    scalars = [s for s in alternatives if s is not objects[0]]
    if not all(is_scalar(s) for s in scalars):
        sys.exit(f"{name}: query parameter `{param}` has non-scalar alternatives besides its object")
    fields = objects[0]["properties"]
    # A required parameter makes the object's required fields required inputs,
    # unless a scalar alternative alone also satisfies it: then every input is
    # optional, and choosing one form is left to the vendor.
    required = [] if scalars else objects[0].get("required") or []
    expanded = []
    if scalars:
        scalar = copy.deepcopy(scalars[0]) if len(scalars) == 1 else {"type": "string"}
        description = scalar.pop("description", None) or parameter.get("description")
        expanded.append({
            "name": param,
            "in": "query",
            **({"description": description} if description else {}),
            "schema": scalar,
        })
    for field, field_schema in fields.items():
        field_schema = copy.deepcopy(deref(spec, field_schema))
        if not is_scalar(field_schema):
            sys.exit(f"{name}: field `{field}` of the object query parameter `{param}` is not a scalar")
        description = field_schema.pop("description", None) or parameter.get("description")
        expanded.append({
            "name": wire_name(field),
            "in": "query",
            **({"description": description} if description else {}),
            **({"required": True} if parameter.get("required") and field in required else {}),
            "schema": field_schema,
        })
    if scalars:
        print(f"note: {name}: `{param}` is either `{param}` or "
              f"{', '.join(f'`{wire_name(f)}`' for f in fields)}; send one form")
    return expanded


def union_shapes(schema: dict) -> list:
    """The shapes of a schema's `oneOf` and `anyOf`."""
    return [*(schema.get("oneOf") or []), *(schema.get("anyOf") or [])]


def required_names(spec: dict, schema: dict) -> set:
    """Every field `schema` requires, in any of its parts and shapes."""
    schema = deref(spec, schema)
    names = set(schema["required"]) if isinstance(schema.get("required"), list) else set()
    for part in [*(schema.get("allOf") or []), *union_shapes(schema)]:
        names |= required_names(spec, part)
    return names


def merged_object(spec: dict, name: str, schema: dict) -> dict:
    """`schema` as one plain object: its `allOf` parts merged in, a later part
    refining a field an earlier one declares, and the fields its `oneOf`/`anyOf`
    shapes add to those. None unless every part and shape is an object."""
    schema = deref(spec, schema)
    if schema.get("type") not in (None, "object"):
        return None
    parts = [merged_object(spec, name, part) for part in schema.get("allOf") or []]
    if None in parts:
        return None
    properties, required = {}, []
    for part in [*parts, schema]:
        for field, field_schema in (part.get("properties") or {}).items():
            if field in properties:
                field_schema = {**deref(spec, properties[field]), **deref(spec, field_schema)}
            properties[field] = field_schema
        if isinstance(part.get("required"), list):
            required += [field for field in part["required"] if field not in required]
    shapes = union_shapes(schema)
    if shapes:
        fields, wanted = shape_fields(spec, name, shapes, properties)
        if fields is None:
            return None
        properties.update(fields)
        required += [field for field in wanted if field not in required]
    merged = {"type": "object", "properties": properties}
    if required:
        merged["required"] = required
    return merged


def same_values(spec: dict, one: dict, other: dict) -> bool:
    """Whether two field schemas allow the same values, however they read."""
    def bare(schema):
        return {k: v for k, v in deref(spec, schema).items() if k not in ANNOTATIONS}

    return canonical(bare(one)) == canonical(bare(other))


def shape_fields(spec: dict, name: str, shapes: list, declared: dict = ()) -> tuple:
    """Every field of every shape of a `oneOf`/`anyOf` (create or merge, say), and
    the fields every shape requires. The fields are offered as inputs, and the
    vendor validates the mix. A field `declared` beside the shapes stays as it is
    there, however a shape narrows it. A shape may declare no fields and only
    require some (one of two, say); any other without fields gives `(None, [])`."""
    fields, required = {}, None
    for shape in shapes:
        merged = merged_object(spec, name, shape)
        if not merged or not (merged["properties"] or merged.get("required")):
            return None, []
        for field, field_schema in merged["properties"].items():
            if field in declared:
                continue
            known = fields.setdefault(field, field_schema)
            if not same_values(spec, known, field_schema):
                print(f"warning: {name}: the shapes disagree on `{field}`; it keeps the type of the first")
        wanted = merged.get("required") or []
        required = wanted if required is None else [field for field in required if field in wanted]
    return fields, required


def flat_body(spec: dict, name: str, media: dict, what: str = "the request body") -> dict:
    """The plain object a composed request body becomes, so its fields are step
    inputs: the generator lists no fields for a composed schema, which would
    leave one `body` input, and only the declared ones beside a `oneOf`/`anyOf`,
    which would lose what its shapes add. None for a body that stays as it is."""
    schema = deref(spec, media.get("schema") or {})
    shapes = union_shapes(schema)
    if not shapes and not schema.get("allOf"):
        return None
    merged = merged_object(spec, name, schema)
    fields = set(merged["properties"]) if merged else set()
    if not fields or required_names(spec, schema) - fields:
        print(f"note: {name}: {what} cannot be flattened, so it stays one input")
        # Beside shapes the declared fields would be the only inputs, leaving
        # no way to send the rest.
        return {"type": "object"} if shapes and (schema.get("properties") or schema.get("allOf")) else None
    if fields == set(schema.get("properties") or {}) and not schema.get("allOf"):
        # The shapes only constrain the fields the object declares.
        return None
    if shapes:
        print(f"note: {name}: {what} is one of {len(shapes)} shapes; the fields of "
              "all of them are inputs, optional unless every shape requires them")
    return merged


def envelope_of(spec: dict, name: str, media: dict, envelopes: list) -> str:
    """The `body_envelopes` name that wraps this request body, if any."""
    properties = deref(spec, media.get("schema") or {}).get("properties") or {}
    found = [key for key in properties if key in envelopes]
    if len(found) > 1:
        sys.exit(f"{name}: request body has several envelopes {found}")
    return found[0] if found else None


def unwrap_envelope(spec: dict, name: str, body: dict, media: dict, envelopes: list) -> str:
    """A body such as `{"ticket": {...}}` takes the ticket's fields as step
    inputs: the body schema becomes the envelope's schema, and the template
    wraps the fields back into `ticket`. Returns the envelope it unwrapped."""
    key = envelope_of(spec, name, media, envelopes)
    if key is None:
        return None
    wrapper = deref(spec, media.get("schema") or {})
    properties = wrapper["properties"]
    envelope = deref(spec, properties[key])
    schema = properties[key]
    alternatives = union_shapes(envelope)
    flat = (
        flat_body(spec, name, {"schema": schema}, f"`{key}`")
        if envelope.get("properties") or envelope.get("allOf")
        else None
    )
    if flat and not flat.get("properties"):
        media["schema"] = {**wrapper, "properties": {**properties, key: flat}}
        return key
    if envelope.get("allOf") and flat is None:
        if envelope.get("properties"):
            media["schema"] = {**wrapper, "properties": {**properties, key: {"type": "object"}}}
        return key
    fields = None if envelope.get("properties") or flat else shape_fields(spec, name, alternatives)[0]
    if fields and required_names(spec, envelope) - set(fields):
        fields = None
    if not envelope.get("properties") and not flat and not fields:
        print(f"note: {name}: `{key}` declares no fields, so it stays one `{key}` input")
        return key
    dropped = [other for other in properties if other != key]
    required = [field for field in dropped if field in (wrapper.get("required") or [])]
    if required:
        sys.exit(f"{name}: unwrapping `{key}` would drop the required body fields {required}")
    if fields:
        print(f"note: {name}: `{key}` is one of {len(alternatives)} shapes; "
              "the fields of all of them are optional inputs")
        schema = {"type": "object", "properties": fields}
    if flat:
        schema = flat
    if dropped:
        print(f"note: {name}: dropped the body fields {dropped} beside the `{key}` envelope")
    media["schema"] = schema
    # On the request body, where the template's body section can see it.
    body["x-runtara-body-envelope"] = key
    return key


def check_operation(spec: dict, path: str, method: str, op: dict, item: dict, envelopes: list = ()) -> set:
    """Refuse the shapes the templates cannot express yet, and normalize the rest.
    Returns the `envelopes` the operation's body uses."""
    name = op["operationId"]

    for owner in (item, op):
        if "parameters" in owner:
            owner["parameters"] = [
                kept for parameter in owner["parameters"]
                for kept in check_parameter(spec, name, parameter)
            ]

    used = set()
    body = deref(spec, op.get("requestBody"))
    if isinstance(body, dict) and body.get("content"):
        json_types = {k: v for k, v in body["content"].items() if is_json(k)}
        form_types = {} if json_types else {k: v for k, v in body["content"].items() if is_form(k)}
        if not json_types and not form_types:
            sys.exit(
                f"{name}: request body {sorted(body['content'])} is not supported yet; "
                "only JSON and application/x-www-form-urlencoded bodies are "
                "(multipart bodies need template support)"
            )
        chosen_keys = set(json_types or form_types)
        if form_types or chosen_keys != set(body["content"]):
            # The body may be a shared `#/components/requestBodies` entry; copy
            # before narrowing `content` so media/schema dicts are never aliased.
            body = copy.deepcopy(body)
            op["requestBody"] = body
        body["content"] = {k: v for k, v in body["content"].items() if k in chosen_keys}
        if form_types:
            body["x-runtara-form-body"] = True
        flat = {key: schema for key, media in body["content"].items() if (schema := flat_body(spec, name, media))}
        if flat:
            body = copy.deepcopy(body)
            op["requestBody"] = body
            for key, schema in flat.items():
                body["content"][key]["schema"] = schema
        if any(envelope_of(spec, name, media, envelopes) for media in body["content"].values()):
            # The body may be a `#/components/requestBodies` entry other operations
            # share: unwrap this operation's own copy, or the next one would unwrap
            # the already unwrapped fields again.
            body = copy.deepcopy(body)
            op["requestBody"] = body
        for media in body["content"].values():
            used.add(unwrap_envelope(spec, name, body, media, envelopes))

    # An operation with several tags would be rendered once per tag.
    if len(op.get("tags") or []) > 1:
        op["tags"] = op["tags"][:1]

    # Of an operation that declares no 2xx response, openapi-generator takes
    # `default` for the answer: an error's shape. Magento's save of source
    # items declares only 400, 401 and `default`, and answers 200 with `[]`.
    responses = op.get("responses") or {}
    if not any(str(code).startswith("2") for code in responses):
        op["responses"] = {"200": {"description": "OK"}, **responses}
        print(f"note: {name}: declares no 2xx response; its output is `Value`, "
              "not the shape of its `default` response")

    # Facts the logic-less templates branch on, and text they print as is.
    if method != "get":
        op["x-runtara-side-effects"] = True
    op["x-runtara-summary"] = clean_text(op.get("summary") or humanize(name))
    return used - {None}


def drop_connection_parameters(spec: dict, op: dict, item: dict, names: list, locations: tuple) -> set:
    """Parameters that are not step inputs: headers the connection sends
    (`connection_headers`, UPS's `transId`), header or query parameters
    carrying its credential (`connection_parameters`, Slack's `token`), and
    ones the connector leaves out (`omit_parameters`, a filter whose shape no
    step input can carry). Returns the names dropped."""
    dropped = set()
    for owner in (item, op):
        if "parameters" not in owner:
            continue
        kept = []
        for parameter in owner["parameters"]:
            resolved = deref(spec, parameter)
            if resolved.get("in") in locations and resolved.get("name") in names:
                dropped.add(resolved["name"])
            else:
                kept.append(parameter)
        owner["parameters"] = kept
    return dropped


def drop_body_fields(spec: dict, op: dict, names: list) -> set:
    """Top-level fields of a JSON request body the connector leaves out
    (`omit_fields`): ones that change what the response is (Exa's `stream`
    answers with server-sent events) or that the vendor ignores. The body's
    schema becomes a copy without them, so a component other operations or
    responses share keeps them. Returns the names dropped."""
    if not names:
        return set()
    dropped = set()
    body = deref(spec, op.get("requestBody"))
    for media_type, media in ((body or {}).get("content") or {}).items():
        if not is_json(media_type) or not isinstance(media, dict):
            continue
        schema = deref(spec, media.get("schema"))
        properties = (schema or {}).get("properties") if isinstance(schema, dict) else None
        omitted = set(properties or ()) & set(names)
        if not omitted:
            continue
        required = omitted & set(schema.get("required") or ())
        if required:
            sys.exit(f"{op.get('operationId')}: omit_fields lists the required field(s) {sorted(required)}")
        copied = copy.deepcopy(schema)
        for name in omitted:
            del copied["properties"][name]
        media["schema"] = copied
        dropped |= omitted
    return dropped


def query_object_option(value) -> tuple:
    """A `query_objects` entry: its description, alone or with `required`."""
    if isinstance(value, str):
        value = {"description": value}
    if (not isinstance(value, dict) or set(value) - {"description", "required"}
            or not isinstance(value.get("description"), str) or not value["description"].strip()
            or not isinstance(value.get("required", False), bool)):
        sys.exit("query_objects maps each object's name to the description of its input, "
                 "or to `{description: …, required: true}`")
    return value["description"].strip(), value.get("required", False)


def collapse_query_objects(spec: dict, op: dict, item: dict, objects: dict) -> set:
    """`query_objects`: object name -> description (or `{description,
    required}`). The query parameters a vendor declares one per key of one
    object, at fixed indices, become that object: one free-form `deepObject`
    parameter under the object's name, so a caller can send any keys and
    indices. Magento declares its search criteria as
    `searchCriteria[filterGroups][0][filters][0][field]` and so on, which
    allow one filter and one sort order; collapsed, `searchCriteria` takes
    every filter group, filter and sort order Magento does. `required` is for
    an API that refuses a request without the object, though its spec makes
    every key optional, as Magento's does. Returns the objects collapsed."""
    if not objects:
        return set()
    if not isinstance(objects, dict):
        sys.exit("query_objects maps each object's name to the description of its input")
    options = {name: query_object_option(value) for name, value in objects.items()}
    collapsed = set()
    for owner in (item, op):
        if "parameters" not in owner:
            continue
        kept, made = [], {}
        for parameter in owner["parameters"]:
            resolved = deref(spec, parameter)
            name = str(resolved.get("name", ""))
            prefix = name.split("[", 1)[0]
            if resolved.get("in") != "query" or "[" not in name or prefix not in options:
                kept.append(parameter)
                continue
            if prefix not in made:
                description, required = options[prefix]
                made[prefix] = {
                    "name": prefix,
                    "in": "query",
                    "description": description,
                    **({"required": True} if required else {}),
                    "style": "deepObject",
                    "explode": True,
                    "schema": {"type": "object", "additionalProperties": True},
                }
                kept.append(made[prefix])
            if resolved.get("required"):
                made[prefix]["required"] = True
            collapsed.add(prefix)
        owner["parameters"] = kept
    return collapsed


def drop_no_content_body(spec: dict, op: dict) -> None:
    """A 204 (No Content) answer has no body, though a spec may give it one:
    eBay's give theirs the error schema, which would make a successful delete
    return an "error". Only its description stays."""
    responses = op.get("responses") or {}
    if "204" in responses:
        responses["204"] = {key: value for key, value in deref(spec, responses["204"]).items()
                            if key != "content"}


def is_pinned(spec: dict, parameter: dict, names: set) -> bool:
    resolved = deref(spec, parameter)
    return resolved.get("in") == "path" and resolved.get("name") in names


def strip_path_prefix(spec: dict, path: str, op: dict, item: dict, prefix) -> tuple:
    """`connection_path_prefix`: the start of every path, whose values the
    connection's base URL carries, as BigCommerce's
    `https://api.bigcommerce.com/stores/<hash>` carries `/stores/{store_hash}`.
    It is cut from the path, and the path parameters it names are no step
    inputs. Returns the path and the names dropped."""
    if not prefix:
        return path, set()
    rest = path[len(prefix):]
    if not path.startswith(prefix) or rest[:1] not in ("", "/"):
        sys.exit(f"{op['operationId']}: `{path}` does not start with connection_path_prefix `{prefix}`")
    names = set(re.findall(r"\{([^{}]+)\}", prefix))
    declared = {
        deref(spec, parameter).get("name")
        for owner in (item, op)
        for parameter in owner.get("parameters") or []
        if deref(spec, parameter).get("in") == "path"
    }
    missing = names - declared
    if missing:
        sys.exit(f"{op['operationId']}: connection_path_prefix `{prefix}` names {sorted(missing)}, "
                 "which are no path parameters of it")
    if "parameters" in op:
        op["parameters"] = [p for p in op["parameters"] if not is_pinned(spec, p, names)]
    return rest or "/", names


def _valid_path_prefix(prefix) -> bool:
    return (
        isinstance(prefix, str)
        and prefix.startswith("/")
        and not prefix.endswith("/")
        and "?" not in prefix
        and "#" not in prefix
        and bool(re.search(r"\{[^{}]+\}", prefix))
    )


def check_path_prefix(prefix) -> None:
    if prefix is None:
        return
    if not _valid_path_prefix(prefix):
        sys.exit(f"connection_path_prefix `{prefix}` is no path starting with `/` that names a path "
                 "parameter (`/stores/{store_hash}`)")


def pin_path_parameters(spec: dict, path: str, op: dict, item: dict, names: list) -> tuple:
    """A path parameter listed in `pinned_path_parameters` is fixed to the
    spec's own default: UPS's `/shipments/{version}/ship` with `version`
    defaulting to `v2409` becomes `/shipments/v2409/ship`, the API version the
    generated types describe, and is no step input. Returns the path and the
    names pinned."""
    values = {}
    # Operation parameters override path-level ones of the same name.
    for owner in (item, op):
        for parameter in owner.get("parameters") or []:
            if is_pinned(spec, parameter, names):
                resolved = deref(spec, parameter)
                default = deref(spec, resolved.get("schema") or {}).get("default")
                if default is None:
                    sys.exit(f"{op['operationId']}: pinned path parameter `{resolved['name']}` has no default")
                values[resolved["name"]] = str(default)
    for name, value in values.items():
        path = path.replace("{" + name + "}", urllib.parse.quote(value, safe=""))
    if "parameters" in op:
        op["parameters"] = [p for p in op["parameters"] if not is_pinned(spec, p, set(values))]
    return path, set(values)


def inline_refs(sliced: dict, spec: dict) -> None:
    """Replace two kinds of `$ref` with the schema they point to:

    - a `$ref` to an enum schema, so the field renders as its value type (the
      generator would otherwise reference an enum type);
    - a `$ref` into a component's internals (`…/Deal/properties/status`), so
      the field is labelled by its own name and resolves inside the slice.

    Keys next to a `$ref` (a description, say) are kept. Components nothing
    references any more are then dropped."""
    schemas = sliced["components"].get("schemas", {})

    def target(ref):
        if not isinstance(ref, str) or not ref.startswith("#/components/"):
            return None
        if ref.count("/") > 3:
            return resolve(spec, ref)
        schema = schemas.get(ref.rsplit("/", 1)[1]) if ref.startswith("#/components/schemas/") else None
        # An enum written in parts is one too: Shippo's `CustomsDeclarationIncotermEnum`
        # is an `allOf` of the incoterm string and its values.
        scalar = scalar_all_of(sliced, schema) if isinstance(schema, dict) else None
        if scalar is not None:
            schema = {**scalar, **{key: value for key, value in schema.items() if key != "allOf"}}
        if isinstance(schema, dict) and "enum" in schema and schema.get("type") != "object":
            return schema
        return None

    def replace(node, properties=False, expanding=()):
        if isinstance(node, list):
            return [replace(value, expanding=expanding) for value in node]
        if not isinstance(node, dict):
            return node
        if properties:
            return {name: replace(schema, expanding=expanding) for name, schema in node.items()}
        ref = node.get("$ref")
        schema = target(ref)
        if schema is not None and ref not in expanding:
            siblings = {key: value for key, value in node.items() if key != "$ref"}
            return replace({**copy.deepcopy(schema), **siblings}, expanding=expanding + (ref,))
        return {
            key: replace(value, properties=True, expanding=expanding)
            if key in NAME_MAPS and isinstance(value, dict)
            else value if key in DATA_KEYS
            else replace(value, expanding=expanding)
            for key, value in node.items()
        }

    sliced["paths"] = replace(sliced["paths"])
    sliced["components"] = replace(sliced["components"])
    prune_components(sliced)


def prune_components(sliced: dict) -> None:
    reachable, pending = set(), set()
    refs_in(sliced["paths"], pending)
    while pending:
        ref = pending.pop()
        if ref not in reachable:
            reachable.add(ref)
            refs_in(resolve(sliced, ref), pending)
    for kind in list(sliced["components"]):
        if kind == "securitySchemes":
            continue
        entries = sliced["components"][kind]
        for name in list(entries):
            if f"#/components/{kind}/{name}" not in reachable:
                del entries[name]
        if not entries:
            del sliced["components"][kind]


def inline_example_refs(sliced: dict, spec: dict) -> None:
    """`refs_in` skips examples (they are data), so a `$ref` to
    `#/components/examples/…` is replaced by the example it names."""
    def visit(node):
        examples = node.get("examples")
        if isinstance(examples, dict):
            for key, example in examples.items():
                if isinstance(example, dict) and isinstance(example.get("$ref"), str):
                    examples[key] = copy.deepcopy(deref(spec, example))

    walk_schema(sliced, visit)


# The keywords that apply to one JSON type only.
TYPE_KEYWORDS = {
    "array": ("items", "minItems", "maxItems", "uniqueItems"),
    "object": ("properties", "required", "additionalProperties", "minProperties", "maxProperties"),
    "string": ("pattern", "minLength", "maxLength"),
}


# Schema keywords a parameter may carry by mistake, written beside its
# `schema` instead of in it (PayPal's disputes: `enum` on `dispute_state`).
PARAMETER_SCHEMA_KEYWORDS = ("type", "format", "enum", "default", "items", "minimum", "maximum",
                             "minLength", "maxLength", "pattern", "maxItems", "minItems")
SCALAR_TYPES = ("string", "number", "integer", "boolean")
# What a fragment of a scalar `allOf` may say: how the value reads or what it
# may be, never a shape of its own.
SCALAR_FRAGMENT_KEYS = set(ANNOTATIONS) | {"type", "format", "enum", "minimum", "maximum",
                                           "exclusiveMinimum", "exclusiveMaximum", "multipleOf",
                                           "minLength", "maxLength", "pattern", "nullable",
                                           "readOnly", "writeOnly"}


def scalar_all_of(sliced: dict, node: dict):
    """The scalar an `allOf` stands for, if it is a `$ref` to a scalar schema
    plus fragments that only describe or constrain it: PayPal's
    `cancel_url` is `allOf: [$ref url, {format: uri, description}]`, which
    openapi-generator types as a bare `Option`. `None` for any other `allOf`."""
    parts = node.get("allOf")
    if not isinstance(parts, list) or not all(isinstance(part, dict) for part in parts):
        return None
    refs = [part for part in parts if "$ref" in part]
    if len(refs) != 1 or not str(refs[0]["$ref"]).startswith("#/components/schemas/"):
        return None
    target = resolve(sliced, refs[0]["$ref"])
    if not isinstance(target, dict) or target.get("type") not in SCALAR_TYPES \
            or not set(target) <= SCALAR_FRAGMENT_KEYS:
        return None
    merged = copy.deepcopy(target)
    for part in parts:
        if part is refs[0]:
            continue
        if not set(part) <= SCALAR_FRAGMENT_KEYS or part.get("type", target["type"]) != target["type"]:
            return None
        merged.update(copy.deepcopy(part))
    return merged


ANY_VALUE_TYPES = {"boolean", "number", "string", "array", "object"}


def accepts_any(spec: dict, schema) -> bool:
    """Whether a schema takes every JSON value: no constraint at all, or a
    `oneOf`/`anyOf` of each JSON type, objects without declared fields (Exa's
    `JsonValue`: null, boolean, number, string, array of itself, object)."""
    schema = deref(spec, schema)
    if schema is True:
        return True
    if not isinstance(schema, dict):
        return False
    if not set(schema) - set(ANNOTATIONS) - {"nullable"}:
        return True
    alternatives = schema.get("oneOf") or schema.get("anyOf")
    if not isinstance(alternatives, list) or set(schema) - set(ANNOTATIONS) - {"nullable", "oneOf", "anyOf"}:
        return False
    types = set()
    for alternative in alternatives:
        alternative = deref(spec, alternative)
        if not isinstance(alternative, dict):
            return False
        kind = alternative.get("type")
        if kind == "object" and alternative.keys() & {"properties", "required", "allOf", "oneOf", "anyOf"}:
            return False
        if kind in ("null", None) and len(alternative) <= 1:
            continue
        types.add("number" if kind == "integer" else kind)
    return ANY_VALUE_TYPES <= types


def normalize_schemas(sliced: dict) -> None:
    def visit(node):
        # A parameter's schema keywords go in its schema.
        if node.get("in") in ("path", "query", "header", "cookie") and isinstance(node.get("schema"), dict):
            for key in PARAMETER_SCHEMA_KEYWORDS:
                if key in node:
                    value = node.pop(key)
                    node["schema"].setdefault(key, value)
        # A scalar described in parts is that scalar; the node's own keywords
        # (a label, a description beside the `allOf`) win.
        scalar = scalar_all_of(sliced, node)
        if scalar is not None:
            del node["allOf"]
            for key, value in scalar.items():
                node.setdefault(key, value)
        # JSON Schema's list forms, which OpenAPI 3.0 does not have: Slack's
        # `type: [string, "null"]` means a nullable string, and `items: [A, B]`
        # one of A or B. The type list goes first, so that the `items` of an
        # `array` it names stay that array's.
        if isinstance(node.get("type"), list):
            listed = node.pop("type")
            types = [t for t in listed if t != "null"]
            if len(types) < len(listed):
                node["nullable"] = True
            if len(types) == 1:
                node["type"] = types[0]
            elif types:
                # Each alternative takes the keywords of its own type along
                # (`items` goes with `array`, `properties` with `object`).
                node["anyOf"] = [
                    {"type": t, **{key: node[key] for key in TYPE_KEYWORDS.get(t, ()) if key in node}}
                    for t in types
                ]
                for key in {key for t in types for key in TYPE_KEYWORDS.get(t, ())}:
                    node.pop(key, None)
        if isinstance(node.get("items"), list):
            alternatives = node.pop("items")
            if node.get("type") == "array":
                node["items"] = {"anyOf": alternatives}
            else:
                node["anyOf"] = alternatives
        # `type: "null"` alone (a field Slack always sends as null), or as one
        # alternative of a union, is OpenAPI 3.0's `nullable`.
        if node.get("type") == "null":
            del node["type"]
            node["nullable"] = True
        for key in ("anyOf", "oneOf"):
            if isinstance(node.get(key), list):
                kept = [s for s in node[key] if not (isinstance(s, dict) and s.get("type") == "null")]
                if len(kept) < len(node[key]):
                    node["nullable"] = True
                    if kept:
                        node[key] = kept
                    else:
                        # Only ever null: an empty `anyOf` is no valid schema.
                        del node[key]
        # JSON Schema's `const` is not OpenAPI 3.0's, and the generator refuses
        # a spec that has it: the one value a field takes is an `enum` of that
        # value. A boolean has no enum to list, so its `const` is only dropped.
        # (A dict here is a field named `const`, not the keyword.)
        if "const" in node and not isinstance(node["const"], (dict, list)):
            value = node.pop("const")
            if not isinstance(value, bool) and value is not None:
                node.setdefault("enum", [value])
        # Plain `integer` would become i32; vendor ids and amounts outgrow it.
        if node.get("type") == "integer" and "format" not in node:
            node["format"] = "int64"
        # Beside declared fields, `additionalProperties: true` makes the generator
        # lose the model type; every output struct keeps undeclared fields anyway.
        # Exa spells "any value" as a reference to a schema of every JSON type
        # (`JsonValue`), which loses it the same way.
        if node.get("properties") and (
            node.get("additionalProperties") in (True, {}) or accepts_any(sliced, node.get("additionalProperties"))
        ):
            del node["additionalProperties"]
        # A schema's `required` lists field names; one written on the field itself
        # (UPS's `required: SecurePINType`) fails the generator's spec validation.
        # Parameters, request bodies and headers have a boolean `required` of their
        # own, and in a map of names (`components.schemas`) `required` is an entry.
        if isinstance(node.get("required"), (str, bool)) and not node.keys() & {"in", "content", "schema"}:
            del node["required"]
        # An inline object is named after a one-word `title`: the generator spells
        # the struct `Pod` but types the field with the raw `POD` (UPS's proof of
        # delivery), so the title is written as the struct name. A title with
        # spaces is a label, not a name (see `describe_field`).
        title = node.get("title")
        if isinstance(title, str) and is_object(node) and rust_model_name(title) != model_name(title):
            if " " in title.strip():
                # A phrase names the inline object too (Slack's "Conversation IM
                # Channel object"): its words are respelled the generator's way,
                # and the phrase as written stays the field's label.
                node["x-runtara-title"] = title
                node["title"] = " ".join(
                    word if rust_model_name(word) == model_name(word) else rust_model_name(word)
                    for word in title.split(" ")
                )
            else:
                node["title"] = rust_model_name(title)
        for key in ("description", "summary", "title"):
            if isinstance(node.get(key), str):
                node[key] = clean_text(node[key])

    walk_schema(sliced, visit)


def rust_model_name(name: str) -> str:
    """openapi-generator's Rust model name: `EmailCCObject` -> `EmailCcObject`,
    `IPv4Address` -> `Ipv4Address`. The patterns are its `StringUtils.underscore`."""
    spaced = re.sub(r"([A-Z]+)([A-Z][a-z][a-z]+)", r"\1_\2", name)
    spaced = re.sub(r"([a-z\d])([A-Z])", r"\1_\2", spaced)
    return "".join(word[:1].upper() + word[1:].lower() for word in re.split(r"[^A-Za-z0-9]+", spaced) if word)


def rename_schemas(sliced: dict, model_names: dict) -> None:
    """Rename schemas whose Rust struct name differs from the name the templates
    spell their references with (`EmailCCObject` is generated as `EmailCcObject`)
    to the struct name, so both agree, including the inline types named after
    them. A `model_names` entry takes precedence: the schema is renamed to it
    here, so its struct and every use of it take the new name."""
    schemas = sliced["components"].get("schemas", {})
    renames = {
        name: rust_model_name(name) for name in schemas
        if name not in model_names and rust_model_name(name) != model_name(name)
    }
    renames.update({name: new for name, new in model_names.items() if name in schemas})
    for old, new in renames.items():
        if new in schemas and new not in renames:
            if old in model_names:
                sys.exit(f"`model_names` renames schema `{old}` to `{new}`, which the spec also defines")
            sys.exit(f"schema `{old}` is generated as `{new}`, which the spec also defines; "
                     f"rename it with `model_names: {{{old}: <OtherName>}}` in connector.yaml")
    rename_refs(sliced, renames)


def rename_refs(sliced: dict, renames: dict) -> None:
    """Rename schemas, and every `$ref` to them."""
    if not renames:
        return

    def visit(node):
        if isinstance(node, list):
            for value in node:
                visit(value)
        elif isinstance(node, dict):
            ref = node.get("$ref")
            if isinstance(ref, str) and ref.startswith("#/components/schemas/"):
                parts = ref.split("/")
                parts[3] = renames.get(parts[3], parts[3])
                node["$ref"] = "/".join(parts)
            for value in node.values():
                visit(value)

    visit(sliced)
    schemas = sliced["components"].get("schemas", {})
    sliced["components"]["schemas"] = {renames.get(name, name): schema for name, schema in schemas.items()}


def check_input_names(sliced: dict) -> None:
    """Every step input of an operation has its own usable name. A parameter or
    a body field takes its wire name unless `x-runtara-input-name` gives another."""
    for path, item in sliced["paths"].items():
        for method, op in item.items():
            if method not in HTTP_METHODS:
                continue
            fields = [deref(sliced, p) for p in [*item.get("parameters", []), *op.get("parameters", [])]]
            for media in (deref(sliced, op.get("requestBody") or {}).get("content") or {}).values():
                properties = deref(sliced, media.get("schema") or {}).get("properties") or {}
                # A read-only field is never sent, so it is no input: Jira's
                # comment `id` beside the comment's `{id}` in the path.
                fields += [{"name": name, **prop} for name, prop in properties.items()
                           if not prop.get("readOnly")]
                break
            seen = set()
            for field in fields:
                custom = field.get(INPUT_NAME)
                if custom is not None and (
                    not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", str(custom)) or custom in RUST_KEYWORDS
                ):
                    sys.exit(f"{op['operationId']}: {INPUT_NAME} `{custom}` is not a plain name")
                name = custom or field["name"]
                if name in PLATFORM_INPUTS:
                    # A GraphQL operation's inputs are its variables, which are ours to name.
                    fix = ("rename the variable in the operation" if "x-runtara-graphql-document" in op
                           else f"name it with `input_names` in connector.yaml or {INPUT_NAME}")
                    sys.exit(
                        f"{op['operationId']}: the platform sets the input `{name}` on every call, "
                        f"which would overwrite the value; {fix}"
                    )
                if name in seen:
                    sys.exit(f"{op['operationId']}: two inputs are named `{name}`")
                seen.add(name)


def check_names(sliced: dict, operation_ids: list, model_names: dict) -> None:
    reserved = RESERVED_TYPE_NAMES | {model_name(op) + "Input" for op in operation_ids}
    for name in sliced["components"].get("schemas", {}):
        generated = model_names.get(name, model_name(name))
        if generated in reserved:
            sys.exit(
                f"schema `{name}` would generate the type `{generated}`, which the generated "
                f"code already uses; rename it with `model_names: {{{name}: <OtherName>}}` "
                "in connector.yaml"
            )


# The `connector.yaml` lists whose names must each match part of an operation,
# and what `fetch` says about a name that matches nothing.
NAME_LISTS = {
    "body_envelopes": "wrap no request body",
    "connection_headers": "are no header parameter",
    "connection_parameters": "are no header or query parameter",
    "pinned_path_parameters": "are no path parameter",
    "omit_parameters": "are no header or query parameter",
    "omit_fields": "are no field of a JSON request body",
    "read_operations": "are none",
    "query_objects": "start no query parameter",
    "input_names": "are no input",
}


# The `connector.yaml` options that are true or false, and what `fetch` says
# about one set to true that changes nothing.
FLAGS = {
    "opaque_records": "no schema of the listed operations refers to another record",
    "path_parameters_win": "no listed operation's request body repeats one of its path parameters",
    "collapse_schema_aliases": "no schema of the listed operations is an object alias",
}


def check_used(options: dict, used: dict) -> None:
    """A listed name that matched nothing is a typo or a stale entry, and a flag
    set to true that changed nothing is stale."""
    for key, what in NAME_LISTS.items():
        unused = set(options.get(key) or ()) - used.get(key, set())
        if unused:
            sys.exit(f"{key} {sorted(unused)} {what} of the listed operations")
    for key, what in FLAGS.items():
        if options.get(key) and not used.get(key):
            sys.exit(f"{key} is true, but {what}")


def slice_spec(spec: dict, operation_ids: list, model_names: dict = None, body_envelopes: list = (),
               connection_headers: list = (), connection_parameters: list = (),
               pinned_path_parameters: list = (), omit_parameters: list = (),
               omit_fields: list = (), read_operations: list = (), connection_path_prefix: str = None,
               query_objects: dict = (), input_names: dict = (), opaque_records: bool = False,
               path_parameters_win: bool = False, collapse_schema_aliases: bool = False,
               endpoint: str = None) -> dict:
    """Keep the listed operations and every component they reference.

    openapi-generator's FILTER normalizer drops unlisted operations but still
    renders every model in the spec, so the slice is what keeps the generated
    file to the selected surface.
    """
    options = {"body_envelopes": body_envelopes, "connection_headers": connection_headers,
               "connection_parameters": connection_parameters,
               "pinned_path_parameters": pinned_path_parameters,
               "omit_parameters": omit_parameters,
               "omit_fields": omit_fields,
               "read_operations": read_operations,
               "query_objects": query_objects,
               "input_names": input_names,
               "opaque_records": opaque_records,
               "path_parameters_win": path_parameters_win,
               "collapse_schema_aliases": collapse_schema_aliases}
    first = operation_entry(operation_ids[0])[0]
    sliced, used = slice_one(spec, operation_ids, first, model_names or {},
                             connection_path_prefix=connection_path_prefix, endpoint=endpoint, **options)
    check_used(options, used)
    return sliced


def slice_specs(specs: list, config: dict, reads: list = ()) -> dict:
    """The slice of every `spec_sources` entry, paired here with its loaded spec,
    merged into one when there are several. `reads` are operations that only
    read though they are POSTs: a GraphQL API's queries."""
    options = {key: config.get(key) or [] for key in NAME_LISTS}
    options.update({key: flag(config, key) for key in FLAGS})
    options["read_operations"] = [*options["read_operations"], *reads]
    model_names = config.get("model_names") or {}
    first = operation_entry(specs[0][0]["operations"][0])[0]
    slices, used = [], {}
    for source, spec in specs:
        prefix = (source["connection_path_prefix"] if "connection_path_prefix" in source
                  else config.get("connection_path_prefix"))
        sliced, found = slice_one(spec, source["operations"], first, model_names,
                                  connection_path_prefix=prefix,
                                  endpoint=source.get("endpoint"), **options)
        for key, names in found.items():
            used.setdefault(key, set()).update(names)
        slices.append((source.get("name"), sliced))
    # A name only needs to match in one of the specs.
    check_used(options, used)
    default_server = config.get("server")
    for (source, _), entry in zip(specs, slices):
        per_spec = source.get("server") if "server" in source else default_server
        set_server([entry], per_spec)
    listed = [operation_entry(op)[0] for source, _ in specs for op in source["operations"]]
    if len(slices) == 1:
        sliced = slices[0][1]
    else:
        sliced = merge_slices(slices)
        check_names(sliced, listed, model_names)
    # Before the operations are renamed: a key may be the vendor's operationId.
    make_optional(sliced, config.get("optional_fields") or {})
    if config.get("operation_names"):
        rename_operations(sliced, config["operation_names"], listed)
        names = operation_names(config)
        check_names(sliced, [names.get(op, op) for op in listed], model_names)
    retype_titled(sliced, config.get("title_types") or {})
    retype_fields(sliced, config.get("field_types") or {})
    retype_inputs(sliced, config.get("input_types") or {})
    # After `input_types`, so a parameter it makes a list is sent as one.
    if config.get("comma_separated_query_arrays"):
        unexplode_query_arrays(sliced)
    if config.get("html_descriptions"):
        plain_descriptions(sliced)
    return sliced


# What a retyped input keeps of the schema the vendor gave it.
RETYPE_KEPT = ("description", "title", "deprecated", "nullable", "readOnly", "writeOnly", INPUT_NAME)


def retyped_schema(schema: dict, new) -> dict:
    """`schema` given the type (`string`) or schema `new`, keeping what
    `RETYPE_KEPT` names unless `new` gives it."""
    new = copy.deepcopy(new) if isinstance(new, dict) else {"type": new}
    return {**{key: schema[key] for key in RETYPE_KEPT if key in schema}, **new}


def _property_maps(sliced: dict, node: dict) -> list[dict]:
    """Property maps owned directly by `node` or its inline `allOf` members."""
    node = deref(sliced, node)
    maps = []
    if isinstance(node.get("properties"), dict):
        maps.append(node["properties"])
    for member in node.get("allOf") or ():
        if isinstance(member, dict) and "$ref" not in member and isinstance(member.get("properties"), dict):
            maps.append(member["properties"])
    return maps


def retype_fields(sliced: dict, fields: dict) -> None:
    """`field_types`: schema name -> {property: the type or schema the vendor's
    spec should have given it}, for a field `input_types` cannot reach, such as
    one inside the items of a request-body array. Zoho's spec types a record's
    `$append_values` as a string; its API takes an object. A schema written
    inside another is named by the path to it (see `named_schema`):
    WooCommerce's `shop_order.line_items.items.image` is the image of an
    order's line item."""
    schemas = sliced["components"].get("schemas", {})
    for schema, types in fields.items():
        maps = _property_maps(sliced, named_schema(sliced, schemas, schema))
        if not maps:
            sys.exit(f"field_types: `{schema}` is no schema with properties in spec.slice.json")
        known = {prop for props in maps for prop in props}
        unknown = sorted(set(types) - known)
        if unknown:
            sys.exit(f"field_types: `{schema}` in spec.slice.json has no properties {unknown}")
        for name, new in types.items():
            for props in maps:
                if name in props:
                    props[name] = retyped_schema(deref(sliced, props[name]), new)


def named_schema(sliced: dict, schemas: dict, key: str) -> dict:
    """The schema a `field_types` key names: the component of that name, or
    else the one reached from a component by the path after its name, a
    property at each step. `items` is an array's items where the schema at
    that step is an array, and a property of that name anywhere else (a cart's
    `items`). `{}` when the path leads nowhere."""
    if key in schemas:
        return schemas[key]
    name, *steps = key.split(".")
    node = schemas.get(name, {})
    for step in steps:
        node = deref(sliced, node)
        kind = node.get("type")
        array = kind == "array" or (isinstance(kind, list) and "array" in kind) or (
            kind is None and "items" in node and "properties" not in node)
        if step == "items" and array:
            node = node.get("items") or {}
        else:
            node = next((props[step] for props in _property_maps(sliced, node) if step in props), {})
    return node


def retype_inputs(sliced: dict, types: dict) -> None:
    """`input_types`: input name -> the type (`string`) or schema the vendor's
    spec should have given it, applied to the parameters and request-body
    fields of every listed operation. Slack's spec types message timestamps
    (`ts`) as numbers, which would send `1712345678.000100` as
    `1712345678.0001`, another message's id. The field keeps its description
    unless the schema gives one."""
    if not types:
        return

    def retyped(schema: dict, name: str) -> dict:
        return retyped_schema(schema, types[name])

    used = set()
    for item in sliced["paths"].values():
        owners = [item] + [op for method, op in item.items() if method in HTTP_METHODS]
        for owner in owners:
            for parameter in owner.get("parameters") or []:
                parameter = deref(sliced, parameter)
                if parameter.get("name") in types and parameter.get("in") in ("path", "query", "header"):
                    parameter["schema"] = retyped(deref(sliced, parameter.get("schema") or {}), parameter["name"])
                    used.add(parameter["name"])
        for method, op in item.items():
            body = deref(sliced, op.get("requestBody")) if method in HTTP_METHODS else None
            for media in (body or {}).get("content", {}).values():
                properties = deref(sliced, media.get("schema") or {}).get("properties") or {}
                for name in properties.keys() & types.keys():
                    properties[name] = retyped(deref(sliced, properties[name]), name)
                    used.add(name)
    unused = set(types) - used
    if unused:
        sys.exit(f"input_types {sorted(unused)} are no input of the listed operations")


def retype_titled(sliced: dict, types: dict) -> None:
    """`title_types`: a schema title -> the type (`number`) or schema a string
    schema with that title has. BigCommerce's specs write a number as
    `type: string` titled `float` (a product's `price`, a transaction's
    `amount`); its API sends and takes numbers there. The title goes, as it
    only named the type."""
    if not types:
        return
    used = set()

    def visit(node):
        if isinstance(node, list):
            for value in node:
                visit(value)
        elif isinstance(node, dict):
            title = node.get("title")
            if isinstance(title, str) and title in types and node.get("type") == "string":
                retyped = retyped_schema(node, types[title])
                if retyped.get("title") == title:
                    del retyped["title"]
                node.clear()
                node.update(retyped)
                used.add(title)
            for value in node.values():
                visit(value)

    visit(sliced)
    unused = set(types) - used
    if unused:
        sys.exit(f"title_types {sorted(unused)} title no string schema of the listed operations")


def unexplode_query_arrays(sliced: dict) -> None:
    """`comma_separated_query_arrays`: the API reads a list in the query
    comma-separated (BigCommerce's `id:in=4,5,6`), though its spec leaves the
    parameters at OpenAPI's default, one `id:in=` per item. Every array query
    parameter in the `form` style is sent `explode: false`."""
    found = False
    for item in sliced["paths"].values():
        owners = [item] + [op for method, op in item.items() if method in HTTP_METHODS]
        for owner in owners:
            for parameter in owner.get("parameters") or []:
                resolved = deref(sliced, parameter)
                schema = deref(sliced, resolved.get("schema") or {})
                if (resolved.get("in") == "query" and schema.get("type") == "array"
                        and resolved.get("style", "form") == "form"):
                    resolved["explode"] = False
                    found = True
    if not found:
        sys.exit("comma_separated_query_arrays: no listed operation has an array query parameter")


OPERATION_NAME = re.compile(r"[a-z][A-Za-z0-9]*")


def operation_name_entries(names) -> dict:
    """`operation_names`, each entry as `{name, description?, label?}`: a bare
    name, or a mapping that also gives the capability's description, its label,
    or both."""
    if not isinstance(names, dict):
        sys.exit("operation_names maps a listed operationId to the name it is generated under")
    entries = {}
    for vendor, entry in names.items():
        entry = {"name": entry} if not isinstance(entry, dict) else entry
        texts = [entry[key] for key in ("description", "label") if entry.get(key) is not None]
        if (set(entry) - {"name", "description", "label"}
                or any(not isinstance(text, str) or not text.strip() for text in texts)):
            sys.exit(f"operation_names: `{vendor}` takes a name, or `{{name: …, description: …, label: …}}`")
        entries[vendor] = entry
    return entries


def operation_names(config: dict) -> dict:
    """The vendor's operationId -> the one it is generated under."""
    return {vendor: entry.get("name") for vendor, entry in
            operation_name_entries(config.get("operation_names") or {}).items()}


def rename_operations(sliced: dict, names: dict, listed: list) -> None:
    """`operation_names`: the vendor's operationId -> ours, which names the
    capability (`getOrder` is `get-order`), its function and, without a
    summary of the vendor's, its label ("Get Order"). Magento derives its ids
    from the path (`GetV1OrdersId`) and writes no summaries. An entry may also
    give the capability's description, where the vendor's says something else
    (Magento's update of a product reads "Create product") or nothing, and its
    label, where the vendor's summary is a sentence of its reference
    (Shopware's "Create a new Product resources."). `operations:` and the
    other options name the vendor's ids, as the spec does."""
    entries = operation_name_entries(names)
    unknown = sorted(set(entries) - set(listed))
    if unknown:
        sys.exit(f"operation_names {unknown} are not in operations")
    bad = sorted(str(entry.get("name")) for entry in entries.values()
                 if not OPERATION_NAME.fullmatch(str(entry.get("name"))))
    if bad:
        sys.exit(f"operation_names {bad} are not camelCase names (like `getOrder`)")
    final = [entries[op]["name"] if op in entries else op for op in listed]
    twice = sorted({name for name in final if final.count(name) > 1})
    if twice:
        sys.exit(f"operation_names: {twice} would name two operations")
    for item in sliced["paths"].values():
        for method, op in item.items():
            if method in HTTP_METHODS and op["operationId"] in entries:
                entry = entries[op["operationId"]]
                op["operationId"] = entry["name"]
                op["x-runtara-summary"] = clean_text(
                    (entry.get("label") or "").strip() or op.get("summary") or humanize(op["operationId"]))
                if entry.get("description"):
                    op["description"] = entry["description"].strip()


def make_optional(sliced: dict, fields: dict) -> None:
    """`optional_fields`: schema name -> fields the vendor's spec requires but its
    API does not (UPS's label recovery needs one of several keys; its spec
    requires all of them). A request body written in its operation, with no
    schema name of its own, is named by the operation's id (Medusa's
    `PostCustomers` requires every field of a new customer)."""
    schemas = sliced["components"].get("schemas", {})
    inline = {}
    for item in sliced["paths"].values():
        for method, op in item.items():
            if method not in HTTP_METHODS:
                continue
            for media in (op.get("requestBody") or {}).get("content", {}).values():
                if "$ref" not in (media.get("schema") or {"$ref": ""}):
                    inline.setdefault(op["operationId"], []).append(media["schema"])
    for owner, names in fields.items():
        targets = [schemas[owner]] if owner in schemas else inline.get(owner)
        if not targets:
            sys.exit(f"optional_fields: `{owner}` is no schema in spec.slice.json, "
                     "nor a listed operation with a request body of its own")
        for target in targets:
            required = target.get("required") or []
            stale = [name for name in names if name not in required]
            if stale:
                sys.exit(f"optional_fields: `{owner}` in spec.slice.json does not require {stale}")
            target["required"] = [name for name in required if name not in names]
            if not target["required"]:
                del target["required"]


def flag(config: dict, key: str) -> bool:
    """A `connector.yaml` option that is `true` or `false` (the default)."""
    value = config.get(key, False)
    if not isinstance(value, bool):
        sys.exit(f"{key} in connector.yaml is true or false, not {value!r}")
    return value


# What a reference to a record keeps when `opaque_records` makes it any JSON.
OPAQUE_KEPT = ("description", "title", "deprecated", "nullable", "readOnly", "writeOnly")


def make_records_opaque(spec: dict) -> set:
    """`opaque_records`: a property of a component schema that refers to
    another record, a component schema with an `id` of its own (directly, as
    the one part of an `allOf`, as the one part of an `anyOf` or `oneOf`
    beside `{type: null}`, or as an array's items or a map's values), takes
    any JSON instead of that record's type. Shopware's entities refer to
    one another and back (an order's deliveries each carry their order), so
    typed they are infinite, and hundreds of types; its API sends an
    association only when a search asks for it. A schema without an `id` (a
    price, a search's criteria) and what an operation refers to itself stay
    typed. Returns the components whose properties changed."""
    schemas = (spec.get("components") or {}).get("schemas") or {}

    def referred(node) -> tuple:
        """The `$ref` a schema stands for, and whether it may be null: a bare
        `$ref`, the one part of an `allOf`, or the one part of an `anyOf` or
        `oneOf` beside `{type: null}`, as 3.1 writes a nullable reference."""
        if not isinstance(node, dict):
            return None, False
        if "$ref" in node:
            return node["$ref"], False
        parts = node.get("allOf")
        if isinstance(parts, list) and len(parts) == 1 \
                and isinstance(parts[0], dict) and set(parts[0]) == {"$ref"}:
            return parts[0]["$ref"], False
        for key in ("anyOf", "oneOf"):
            parts = node.get(key)
            if not isinstance(parts, list):
                continue
            refs = [part for part in parts if isinstance(part, dict) and set(part) == {"$ref"}]
            nulls = [part for part in parts if part == {"type": "null"}]
            if len(refs) == 1 and nulls and len(refs) + len(nulls) == len(parts):
                return refs[0]["$ref"], True
        return None, False

    def record(node) -> bool:
        ref, _ = referred(node)
        if not isinstance(ref, str) or not ref.startswith("#/components/schemas/") or ref.count("/") != 3:
            return False
        target = deref(spec, {"$ref": ref})
        return isinstance(target, dict) and "id" in (target.get("properties") or {})

    def opaque(node: dict) -> dict:
        kept = {key: node[key] for key in OPAQUE_KEPT if key in node}
        if referred(node)[1]:
            kept["nullable"] = True
        return kept

    def rewrite(node) -> bool:
        changed = False
        if isinstance(node, list):
            for value in node:
                changed |= rewrite(value)
        elif isinstance(node, dict):
            for key, value in node.items():
                if key in DATA_KEYS:
                    continue
                if key in NAME_MAPS and isinstance(value, dict):
                    for name, child in value.items():
                        if record(child):
                            value[name] = opaque(child)
                            changed = True
                        else:
                            changed |= rewrite(child)
                elif key in ("items", "additionalProperties") and record(value):
                    node[key] = opaque(value)
                    changed = True
                else:
                    changed |= rewrite(value)
        return changed

    return {name for name, schema in schemas.items() if rewrite(schema)}


def leave_path_parameters_out_of_body(spec: dict, op: dict, item: dict, dropped: set) -> bool:
    """`path_parameters_win`: a request-body field named like one of the
    operation's path parameters is no input and is not sent; the path
    parameter is the input. Shopware's `PATCH /product/{id}` takes the
    product's `id` in its path and in its body, and keeps the path's. The
    operation gets its own copy of the body schema, the component
    `<OperationId>Body`, without those fields: the schema it copies may be the
    body of an operation that has no such path parameter (a create, whose
    body's `id` is an input). `dropped` are path parameters that are no
    inputs (pinned, or the connection's). Returns whether a field was left
    out."""
    path_names = set()
    for parameter in [*item.get("parameters", []), *op.get("parameters", [])]:
        resolved = deref(spec, parameter)
        if resolved.get("in") == "path" and resolved.get("name") not in dropped:
            path_names.add((resolved.get(INPUT_NAME) or resolved.get("name")).lower())
    body = deref(spec, op.get("requestBody"))
    if not path_names or not isinstance(body, dict) or not body.get("content"):
        return False
    name = model_name(op["operationId"]) + "Body"
    schemas = spec.setdefault("components", {}).setdefault("schemas", {})
    copied = None

    def strip_matching(node: dict) -> bool:
        removed = False
        properties = node.get("properties") or {}
        repeated = [field for field, prop in properties.items()
                    if (prop.get(INPUT_NAME) or field).lower() in path_names
                    and not deref(spec, prop).get("readOnly")]
        if repeated:
            removed = True
            for field in repeated:
                del node["properties"][field]
            if "required" in node:
                node["required"] = [field for field in node["required"] if field not in repeated]
                if not node["required"]:
                    del node["required"]
        if isinstance(node.get("allOf"), list):
            for idx, member in enumerate(node["allOf"]):
                resolved_member = deref(spec, member)
                if not isinstance(resolved_member, dict):
                    continue
                cloned_member = copy.deepcopy(resolved_member)
                if strip_matching(cloned_member):
                    node["allOf"][idx] = cloned_member
                    removed = True
        return removed

    for media in body["content"].values():
        schema = deref(spec, media.get("schema") or {})
        own = copy.deepcopy(schema)
        if not strip_matching(own):
            continue
        if copied is None:
            if name in schemas:
                sys.exit(f"{op['operationId']}: path_parameters_win names this operation's body "
                         f"`{name}`, which is a schema of the spec's already")
            copied = copy.deepcopy(body)
        schemas[name] = own
        break
    if copied is None:
        return False
    # The body may be a `#/components/requestBodies` entry other operations share.
    for media in copied["content"].values():
        media["schema"] = {"$ref": f"#/components/schemas/{name}"}
    op["requestBody"] = copied
    return True


# What OpenAPI 3.2 added to 3.1, which openapi-generator (a 3.1 parser) cannot
# read: `query` and `additionalOperations` methods (never sliced), streamed
# items, a document's `$self`, example values, a discriminator's default, and
# an OAuth flow and metadata URL.
OPENAPI_32_KEYS = ("additionalOperations", "itemSchema", "prefixEncoding", "itemEncoding", "$self",
                   "dataValue", "serializedValue", "defaultMapping", "deviceAuthorization",
                   "oauth2MetadataUrl")


def check_openapi_version(spec: dict, sliced: dict) -> None:
    """OpenAPI 3.0, 3.1 and 3.2. A 3.2 slice must use nothing 3.1 lacks, as it is
    rendered as 3.1 (see `render`). Shopware's spec is 3.2 for a tag's
    `parent` and one streamed response (`itemSchema`), none of them in what
    an agent uses."""
    version = str(spec.get("openapi", ""))
    if not re.match(r"3\.[012](\.|$)", version):
        sys.exit(f"OpenAPI {version} is not supported; 3.0, 3.1 and 3.2 are")
    if not version.startswith("3.2"):
        return
    found = set()

    def visit(node):
        found.update(key for key in OPENAPI_32_KEYS if key in node)
        if node.get("in") == "querystring":
            found.add("in: querystring")

    walk_schema({key: value for key, value in sliced.items() if key != "info"}, visit)
    if found:
        sys.exit(f"the listed operations use what OpenAPI 3.2 added to 3.1, which openapi-generator "
                 f"cannot read yet: {sorted(found)}")


def check_endpoint(endpoint) -> None:
    if endpoint is None:
        return
    if not isinstance(endpoint, str) or not re.fullmatch(r"[A-Za-z0-9_-]+", endpoint):
        sys.exit(f"endpoint `{endpoint}` is no named endpoint identifier (letters, digits, `-`, `_`)")


def rename_inputs(sliced: dict, names) -> set:
    """`input_names`: wire input name -> step input name, applied to parameters
    and writable request-body fields of every listed operation. Writes
    `x-runtara-input-name` so remote specs can rename inputs that collide with
    platform-reserved names (`connection_id`, `_connection`) or read poorly in
    the step editor without keeping a local copy of the spec."""
    if not names:
        return set()
    if not isinstance(names, dict) or any(
        not isinstance(wire, str) or not isinstance(target, str)
        for wire, target in names.items()
    ):
        sys.exit("input_names maps a wire input name to the step input name it is generated under")
    used = set()
    for item in sliced["paths"].values():
        owners = [item] + [op for method, op in item.items() if method in HTTP_METHODS]
        for owner in owners:
            for parameter in owner.get("parameters") or []:
                resolved = deref(sliced, parameter)
                wire = resolved.get("name")
                if wire in names and resolved.get("in") in ("path", "query", "header"):
                    resolved[INPUT_NAME] = names[wire]
                    used.add(wire)
        for method, op in item.items():
            if method not in HTTP_METHODS:
                continue
            body = deref(sliced, op.get("requestBody"))
            for media in (body or {}).get("content", {}).values():
                properties = deref(sliced, media.get("schema") or {}).get("properties") or {}
                for wire, prop in properties.items():
                    if wire in names and not deref(sliced, prop).get("readOnly"):
                        prop[INPUT_NAME] = names[wire]
                        used.add(wire)
    return used


def alias_target(schema: dict, schemas: dict):
    """If `schema` is a pure object alias (`allOf: [$ref Target, {type: object}]`
    with only annotations/extensions beside it), return `Target`; else None."""
    if not isinstance(schema, dict) or "allOf" not in schema:
        return None
    allowed_outer = set(ANNOTATIONS) | {"allOf"}
    if any(k not in allowed_outer and not k.startswith("x-") for k in schema):
        return None
    parts = schema["allOf"]
    if not isinstance(parts, list) or not parts or not all(isinstance(p, dict) for p in parts):
        return None
    refs = []
    allowed_empty_object = set(ANNOTATIONS) | {"type"}
    for part in parts:
        if "$ref" in part:
            if len(part) != 1 or not str(part["$ref"]).startswith("#/components/schemas/"):
                return None
            target = part["$ref"].rsplit("/", 1)[1]
            if target not in schemas:
                return None
            refs.append(target)
        else:
            if any(k not in allowed_empty_object and not k.startswith("x-") for k in part):
                return None
            if part.get("type", "object") != "object":
                return None
    return refs[0] if len(refs) == 1 else None


def collapse_object_aliases(sliced: dict) -> set:
    """`collapse_schema_aliases`: replace `$ref`s to wrapper schemas of the form
    `allOf: [$ref Target, {type: object}]` (used heavily by Workday REST specs
    for per-field WID-suffixed instance references) with direct `$ref`s to
    `Target`, preserving the wrapper's description on the referring node.
    Returns the alias schema names that were collapsed."""
    schemas = sliced["components"].get("schemas") or {}
    direct = {name: target for name, schema in schemas.items() if (target := alias_target(schema, schemas))}
    if not direct:
        return set()

    resolved = {}
    for name in direct:
        cur, seen, desc = name, set(), None
        while cur in direct and cur not in seen:
            seen.add(cur)
            if desc is None and isinstance(schemas[cur].get("description"), str):
                desc = schemas[cur]["description"]
            cur = direct[cur]
        if cur != name:
            resolved[name] = (cur, desc)

    collapsed = set()

    def rewrite(node, properties=False):
        if isinstance(node, list):
            return [rewrite(value) for value in node]
        if not isinstance(node, dict):
            return node
        if properties:
            return {k: rewrite(v) for k, v in node.items()}
        ref = node.get("$ref")
        if isinstance(ref, str) and ref.startswith("#/components/schemas/"):
            target_name = ref.rsplit("/", 1)[1]
            if target_name in resolved:
                final_target, alias_desc = resolved[target_name]
                collapsed.add(target_name)
                out = {k: rewrite(v) for k, v in node.items() if k != "$ref"}
                out["$ref"] = f"#/components/schemas/{final_target}"
                if alias_desc and "description" not in out:
                    out["description"] = alias_desc
                return out
        return {
            key: rewrite(value, properties=True)
            if key in NAME_MAPS and isinstance(value, dict)
            else value if key in DATA_KEYS
            else rewrite(value)
            for key, value in node.items()
        }

    sliced["paths"] = rewrite(sliced["paths"])
    sliced["components"] = rewrite(sliced["components"])
    return collapsed


def slice_one(spec: dict, operation_ids: list, first: str, model_names: dict, body_envelopes=(),
              connection_headers=(), connection_parameters=(), pinned_path_parameters=(),
              omit_parameters=(), omit_fields=(), read_operations=(), connection_path_prefix=None,
              query_objects=(), input_names=(), opaque_records=False, path_parameters_win=False,
              collapse_schema_aliases=False, endpoint=None) -> tuple:
    """The slice of one spec, and the listed names (`NAME_LISTS`) it used, with
    what the `FLAGS` changed under theirs. `first` is the operation that
    carries the agent's module attributes."""
    check_path_prefix(connection_path_prefix)
    check_endpoint(endpoint)
    if is_swagger2(spec):
        spec = convert_swagger2(spec)
    if "openapi" not in spec:
        sys.exit("only OpenAPI 3.x and Swagger 2.0 specs are supported")
    entries = [operation_entry(entry) for entry in operation_ids]
    selectors = [(op_id, selector) for op_id, selector in entries if selector is not None]
    # These options add to or change the spec's components or operationIds.
    spec = (copy.deepcopy(spec) if (opaque_records or path_parameters_win or input_names or selectors or omit_fields)
            else spec)
    seen_ids, seen_selectors = set(), set()
    for op_id, selector in entries:
        if op_id in seen_ids:
            sys.exit(f"operations lists `{op_id}` more than once")
        seen_ids.add(op_id)
        if selector is not None:
            method, path = selector
            if selector in seen_selectors:
                sys.exit(f"operations selects `{method.upper()} {path}` more than once")
            seen_selectors.add(selector)
            item = spec.get("paths", {}).get(path)
            op = item.get(method) if isinstance(item, dict) else None
            if not isinstance(op, dict):
                sys.exit(f"operation `{op_id}`: `{method.upper()} {path}` not found in the spec")
            existing = op.get("operationId")
            if existing and existing != op_id:
                sys.exit(
                    f"operation `{op_id}`: `{method.upper()} {path}` already has operationId "
                    f"`{existing}`; list `{existing}` and rename it in operation_names instead"
                )
            op["operationId"] = op_id
            op["x-runtara-selector"] = f"{method.upper()} {path}"
    opaque = make_records_opaque(spec) if opaque_records else set()

    resolved_ids = [op_id for op_id, _ in entries]
    wanted = set(resolved_ids)
    paths = {}
    for path, item in spec.get("paths", {}).items():
        kept = {m: op for m, op in item.items() if m in HTTP_METHODS and op.get("operationId") in wanted}
        # A path or an operation may name its own server (Exa's Websets live
        # under `https://api.exa.ai/websets`): its path goes before the path.
        for method, op in kept.items():
            prefix = server_prefix(spec, op.get("servers") or item.get("servers"), f"{method.upper()} {path}")
            target = paths.setdefault(prefix + path, {})
            if method in target:
                sys.exit(f"`{method.upper()} {prefix + path}` is listed twice once servers are applied")
            target[method] = {key: value for key, value in op.items() if key != "servers"}
            if "parameters" in item:
                target["parameters"] = item["parameters"]

    found, used = set(), {key: set() for key in (*NAME_LISTS, *FLAGS)}
    sliced_paths = {}
    for path, item in paths.items():
        targets = []
        for method, op in item.items():
            if method not in HTTP_METHODS:
                continue
            found.add(op["operationId"])
            drop_no_content_body(spec, op)
            used["connection_headers"] |= drop_connection_parameters(
                spec, op, item, connection_headers, ("header",))
            used["connection_parameters"] |= drop_connection_parameters(
                spec, op, item, connection_parameters, ("header", "query"))
            used["omit_parameters"] |= drop_connection_parameters(
                spec, op, item, omit_parameters, ("header", "query"))
            used["omit_fields"] |= drop_body_fields(spec, op, omit_fields)
            # Before the check, which takes a collapsed object for a free-form query.
            used["query_objects"] |= collapse_query_objects(spec, op, item, query_objects)
            used["body_envelopes"] |= check_operation(spec, path, method, op, item, body_envelopes)
            # A query sent as a POST (Zoho's COQL) changes nothing.
            if op["operationId"] in read_operations:
                op.pop("x-runtara-side-effects", None)
                used["read_operations"].add(op["operationId"])
            target, stripped = strip_path_prefix(spec, path, op, item, connection_path_prefix)
            target, pinned = pin_path_parameters(spec, target, op, item, pinned_path_parameters)
            used["pinned_path_parameters"] |= pinned
            if path_parameters_win and leave_path_parameters_out_of_body(spec, op, item, pinned | stripped):
                used["path_parameters_win"].add(op["operationId"])
            if op["operationId"] == first:
                op["x-runtara-first"] = True
            if endpoint is not None:
                op["x-runtara-endpoint"] = endpoint
            if connection_path_prefix is not None:
                op["x-runtara-connection-path-prefix"] = connection_path_prefix
            entry = sliced_paths.setdefault(target, {})
            if method in entry:
                sys.exit(f"{op['operationId']}: pinned, it is `{method.upper()} {target}` like another operation")
            entry[method] = op
            targets.append((target, pinned | stripped))
        if "parameters" in item:
            for target, pinned in targets:
                sliced_paths[target]["parameters"] = [
                    p for p in item["parameters"] if not is_pinned(spec, p, pinned)
                ]
    paths = sliced_paths
    missing = wanted - found
    if missing:
        sys.exit(f"operations not found in the spec: {sorted(missing)}")

    pending, seen = set(), set()
    refs_in(paths, pending)
    while pending:
        ref = pending.pop()
        if ref not in seen:
            seen.add(ref)
            refs_in(resolve(spec, ref), pending)

    components = {}
    for ref in sorted(seen):
        _, _, kind, name = ref.split("/", 3)
        components.setdefault(kind, {})[name] = resolve(spec, ref)
    if "securitySchemes" in spec.get("components", {}):
        components["securitySchemes"] = spec["components"]["securitySchemes"]

    used["opaque_records"] = opaque & set(components.get("schemas", {}))

    sliced = {key: spec[key] for key in ("openapi", "info", "servers", "security") if key in spec}
    sliced["paths"] = paths
    sliced["components"] = components
    inline_example_refs(sliced, spec)
    inline_refs(sliced, spec)
    normalize_schemas(sliced)
    used["collapse_schema_aliases"] = collapse_object_aliases(sliced) if collapse_schema_aliases else set()
    # A scalar `allOf` or collapsed object alias no longer refers to its schema.
    prune_components(sliced)
    rename_schemas(sliced, model_names)
    check_names(sliced, resolved_ids, model_names)
    used["input_names"] = rename_inputs(sliced, input_names)
    check_input_names(sliced)
    check_openapi_version(spec, sliced)
    return sliced, used


def canonical(value) -> str:
    return json.dumps(value, sort_keys=True)


def server_urls(servers) -> str:
    """What `servers` say about the requests: each URL and its variables'
    values. The descriptions are left out, as specs of one API word them
    differently (Zoho's)."""
    return canonical([
        {
            "url": server.get("url"),
            "variables": {
                name: {key: value for key, value in (variable or {}).items() if key != "description"}
                for name, variable in (server.get("variables") or {}).items()
            },
        }
        for server in servers or []
    ])


def server_prefix(spec: dict, servers, where: str) -> str:
    """The path an operation's own `servers` put before its path, relative to
    the spec's: `https://api.exa.ai/websets` under `https://api.exa.ai` is
    `/websets`. The host a request goes to is the connection's, so a server on
    another host, or outside the spec's path, cannot be followed."""
    if not servers:
        return ""
    own = urllib.parse.urlsplit(resolved_url(servers[0]))
    spec_servers = spec.get("servers") or [{"url": "/"}]
    base = urllib.parse.urlsplit(resolved_url(spec_servers[0]))
    if (own.scheme or base.scheme) and (own.scheme, own.netloc) != (base.scheme, base.netloc):
        sys.exit(f"`{where}` names the server `{servers[0].get('url')}`, on another host than the spec's "
                 f"`{spec_servers[0].get('url')}`; list it under `specs:` with a `server` (or `endpoint`) of its own")
    own_path, base_path = own.path.rstrip("/"), base.path.rstrip("/")
    if not (own_path + "/").startswith(base_path + "/"):
        sys.exit(f"`{where}` names the server `{servers[0].get('url')}`, whose path is outside the spec's "
                 f"`{base_path or '/'}`")
    return own_path[len(base_path):]


def resolved_url(server: dict) -> str:
    """A server's URL with each variable at its default (one without stays
    `{name}`)."""
    url = server.get("url") or ""
    for name, variable in (server.get("variables") or {}).items():
        if "default" in (variable or {}):
            url = url.replace("{" + name + "}", str(variable["default"]))
    return url


def slice_endpoint(sliced: dict):
    """The named endpoint (`x-runtara-endpoint`) of a slice's operations, or None."""
    for item in sliced.get("paths", {}).values():
        for method, op in item.items():
            if method in HTTP_METHODS:
                return op.get("x-runtara-endpoint")
    return None


def fold_base_paths(slices: list) -> None:
    """Specs of one API whose servers differ only in the path after one origin
    (eBay's `https://api.ebay.com{basePath}`, a base path per API) become one
    server, the origin, each spec's path moving into its own paths. Specs that
    route through different named endpoints (`endpoint:` on a `specs:` entry, as
    Twilio splits `api.twilio.com`, `lookups.twilio.com` and `verify.twilio.com`)
    may have distinct origins per endpoint; each still folds its own server path.
    The generated requests share the first server's base path, so a spec's other
    servers are dropped. Specs whose servers already match are left alone."""
    if len({server_urls(sliced.get("servers")) for _, sliced in slices}) <= 1:
        return
    split = []
    for name, sliced in slices:
        servers = sliced.get("servers") or [{}]
        url = urllib.parse.urlsplit(resolved_url(servers[0]))
        if not url.scheme or not url.netloc or url.query or url.fragment or "{" in url.geturl():
            sys.exit(f"the specs list different `servers`, and `{name}`'s first one is no URL of a host "
                     "and a path; the generated requests share one base path")
        split.append((f"{url.scheme}://{url.netloc}", url.path.rstrip("/"), slice_endpoint(sliced)))
    by_endpoint = {}
    for origin, _, endpoint in split:
        by_endpoint.setdefault(endpoint, set()).add(origin)
    for endpoint, origins in by_endpoint.items():
        if len(origins) > 1:
            which = f" for endpoint `{endpoint}`" if endpoint else ""
            sys.exit(f"the specs list `servers` on different hosts{which} ({', '.join(sorted(origins))}); "
                     "the generated requests share one base path")
    shared_origin = next((origin for origin, _, ep in split if ep is None), split[0][0])
    for (name, sliced), (origin, base, endpoint) in zip(slices, split):
        if endpoint:
            print(f"note: {name}: its paths go under endpoint `{endpoint}` ({origin}{base or '/'})")
        else:
            print(f"note: {name}: its paths go under {origin}{base or '/'}, as its `servers` say; "
                  "the specs share the host")
        if base:
            sliced["paths"] = {base + path: item for path, item in sliced["paths"].items()}
        sliced["servers"] = [{"url": shared_origin}]


def rename_components(sliced: dict, kind: str, renames: dict) -> None:
    """Rename `#/components/<kind>` entries other than schemas, and every
    `$ref` to them."""
    prefix = f"#/components/{kind}/"

    def visit(node):
        if isinstance(node, list):
            for value in node:
                visit(value)
        elif isinstance(node, dict):
            ref = node.get("$ref")
            if isinstance(ref, str) and ref.startswith(prefix):
                name, _, rest = ref[len(prefix):].partition("/")
                if name in renames:
                    node["$ref"] = prefix + renames[name] + ("/" + rest if rest else "")
            for value in node.values():
                visit(value)

    visit(sliced)
    entries = sliced["components"].get(kind, {})
    sliced["components"][kind] = {renames.get(name, name): value for name, value in entries.items()}


def set_server(slices: list, server) -> None:
    """`server`: the one URL the specs' paths are relative to, for an API whose
    specs list different servers. PayPal's name the sandbox first in some and
    only production in others; the host a request goes to is the connection's
    anyway, so the generated paths only need the server's own path."""
    if server is None:
        return
    url = urllib.parse.urlsplit(server if isinstance(server, str) else "")
    if url.scheme != "https" or not url.netloc or url.query or url.fragment or "{" in server:
        sys.exit(f"server `{server}` is no https URL of a host (and a path)")
    base = url.path.rstrip("/")
    for name, sliced in slices:
        # Only the host may differ: a spec whose paths are relative to another
        # path (`/v2`) would lose it, and its requests would miss.
        for listed in sliced.get("servers") or []:
            own = urllib.parse.urlsplit(resolved_url(listed)).path.rstrip("/")
            if own != base:
                sys.exit(f"server `{server}`: {name or 'the spec'} lists `{listed.get('url')}`, whose "
                         f"path `{own or '/'}` its paths are relative to; give `server` that path")
        sliced["servers"] = [{"url": server.rstrip("/")}]


def merge_slices(slices: list) -> dict:
    """One slice from the slices of several specs of the same API, each paired
    with its `specs:` name. Paths are unioned. Two specs that define a schema
    differently under one generated name (UPS's Tracking and Shipping both
    define `ErrorResponse`) each get it renamed `<spec name><Schema>`
    (`TrackingErrorResponse`); a schema they define identically is kept once."""
    # Names are compared as the prefixes they become: `Tracking` and `tracking`
    # would rename a schema to the same `TrackingErrorResponse`, forever.
    prefixes = [rust_model_name(name or "") for name, _ in slices]
    if not all(prefixes) or len(set(prefixes)) != len(prefixes):
        sys.exit("each entry of `specs` needs a `name` of its own, "
                 "not one that differs from another only in case or punctuation")
    fold_base_paths(slices)

    # Until no generated name clashes: renaming a schema changes the schemas
    # that refer to it, which may then differ between the specs too.
    while True:
        defined = {}
        for name, sliced in slices:
            for schema, value in sliced["components"].get("schemas", {}).items():
                defined.setdefault(model_name(schema), {})[name] = (schema, canonical(value))
        clashes = {generated: by_spec for generated, by_spec in defined.items() if len(set(by_spec.values())) > 1}
        if not clashes:
            break
        for name, sliced in slices:
            renames = {
                by_spec[name][0]: rust_model_name(f"{name}_{generated}")
                for generated, by_spec in clashes.items() if name in by_spec
            }
            for old, new in renames.items():
                if new in defined:
                    sys.exit(f"schema `{old}` of `{name}` would be renamed `{new}`, which a spec already defines")
            rename_refs(sliced, renames)

    # The other components (parameters, request bodies, …) generate no types:
    # one the specs define differently under one name (Zoho's `Module`
    # parameter) is renamed for each spec, which the generated code never shows.
    defined = {}
    for name, sliced in slices:
        for kind, entries in sliced["components"].items():
            if kind not in ("schemas", "securitySchemes"):
                for entry, value in entries.items():
                    defined.setdefault((kind, entry), {})[name] = canonical(value)
    for name, sliced in slices:
        for kind in list(sliced["components"]):
            renames = {
                entry: rust_model_name(f"{name}_{entry}")
                for (clash_kind, entry), by_spec in defined.items()
                if clash_kind == kind and name in by_spec and len(set(by_spec.values())) > 1
            }
            for old, new in renames.items():
                if new in sliced["components"][kind] or any(new in s["components"].get(kind, {}) for _, s in slices):
                    sys.exit(f"`#/components/{kind}/{old}` of `{name}` would be renamed `{new}`, which a spec already defines")
            rename_components(sliced, kind, renames)

    merged = {key: slices[0][1][key] for key in ("openapi", "info", "servers", "security") if key in slices[0][1]}
    merged["paths"], merged["components"] = {}, {}
    for name, sliced in slices:
        for path, item in sliced["paths"].items():
            target = merged["paths"].setdefault(path, {})
            for key, value in item.items():
                if key in target and (key in HTTP_METHODS or canonical(target[key]) != canonical(value)):
                    sys.exit(f"`{path}` has `{key}` in more than one spec")
                target[key] = value
        for kind, entries in sliced["components"].items():
            for entry, value in entries.items():
                kept = merged["components"].setdefault(kind, {}).setdefault(entry, value)
                # The templates do not render security schemes; the first spec's stay.
                if kind != "securitySchemes" and canonical(kept) != canonical(value):
                    sys.exit(f"`#/components/{kind}/{entry}` differs between the specs")
    return merged


# Words generated labels spell in their usual form rather than capitalized.
LABEL_WORDS = {
    "id": "ID", "ids": "IDs", "url": "URL", "urls": "URLs", "uri": "URI",
    "api": "API", "html": "HTML", "cc": "CC", "bcc": "BCC", "sku": "SKU",
    "skus": "SKUs", "vat": "VAT", "utc": "UTC", "ip": "IP", "json": "JSON",
    "xml": "XML", "csv": "CSV", "pdf": "PDF", "sms": "SMS", "iban": "IBAN",
    "bic": "BIC", "ean": "EAN", "gtin": "GTIN", "upc": "UPC", "uuid": "UUID",
    "iso": "ISO", "http": "HTTP", "https": "HTTPS", "oauth": "OAuth",
}


def humanize(name: str) -> str:
    """`person_id`, `personId` and `person-id` all become `Person ID`, and
    `page[size]` becomes `Page Size`."""
    spaced = re.sub(r"([a-z0-9])([A-Z])", r"\1 \2", name)
    spaced = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1 \2", spaced)
    words = [word for word in re.split(r"[\s_\-.\[\]]+", spaced) if word]
    return " ".join(LABEL_WORDS.get(word.lower(), word[:1].upper() + word[1:]) for word in words)


def scalar_text(value):
    """A scalar as the plain text `#[field(example = …)]` shows, else None."""
    if isinstance(value, str):
        return clean_text(value)
    if isinstance(value, (bool, int, float)):
        return json.dumps(value)
    return None


def scalar_json(value):
    """A scalar as the JSON text `#[field(default = …)]` parses, else None."""
    if isinstance(value, (str, bool, int, float)):
        return clean_text(json.dumps(value))
    return None


def describe_field(target: dict, name: str, schema: dict, labels: dict, required: bool) -> None:
    """Mark a parameter or property with the label, example and default the
    templates render. A `connector.yaml` label wins; then the vendor's `title`,
    but only when it reads as a phrase (one-word titles name models); then the
    humanized field name. Required fields get no default: the metadata would
    then call them optional while the step still has to send them."""
    title = schema.get("x-runtara-title", schema.get("title"))
    input_name = target.get(INPUT_NAME, name)
    if name in labels or input_name in labels:
        label = labels.get(name, labels.get(input_name))
    elif isinstance(title, str) and " " in title.strip():
        label = title.strip()
    else:
        label = humanize(input_name)
    target["x-runtara-label"] = clean_text(label)
    example = scalar_text(target.get("example", schema.get("example")))
    if example is not None:
        target["x-runtara-example"] = example
    default = scalar_json(schema.get("default"))
    if default is not None and not required:
        target["x-runtara-default"] = default


def describe_fields(node, labels: dict) -> None:
    """Annotate every parameter and schema property under `node`."""
    if isinstance(node, list):
        for value in node:
            describe_fields(value, labels)
        return
    if not isinstance(node, dict):
        return
    is_parameter = (
        isinstance(node.get("name"), str)
        and node.get("in") in ("path", "query", "header", "cookie")
        and ("schema" in node or "content" in node)
    )
    if is_parameter:
        describe_field(node, node["name"], node.get("schema") or {}, labels, bool(node.get("required")))
    properties = node.get("properties")
    if isinstance(properties, dict):
        required = node.get("required") if isinstance(node.get("required"), list) else []
        for name, prop in list(properties.items()):
            if not isinstance(prop, dict):
                continue
            if "$ref" in prop:
                # openapi-generator drops keys beside a `$ref` (OpenAPI 3.0 ignores
                # them), label included; `allOf` of the one `$ref` is the same type
                # and keeps them.
                prop = properties[name] = {"allOf": [{"$ref": prop["$ref"]}],
                                           **{key: value for key, value in prop.items() if key != "$ref"}}
            describe_field(prop, name, prop, labels, name in required)
            describe_fields(prop, labels)
    for key, value in node.items():
        # `properties` maps names to schemas and was walked above; the rest is data.
        if key == "responses" and isinstance(value, dict):
            describe_fields(list(value.values()), labels)
        elif key not in ("properties",) + DATA_KEYS:
            describe_fields(value, labels)


def decoded_example(example):
    """A response example, with the JSON document decoded when the spec gives it
    as a string (Jira's are all written this way)."""
    if isinstance(example, str):
        try:
            decoded = json.loads(example)
        except ValueError:
            return example
        if isinstance(decoded, (dict, list)):
            return decoded
    return example


def response_examples(spec: dict) -> dict:
    """operationId -> the JSON example of its first 2xx response, if any. Of
    several named examples it is the first by name, not the first as written:
    `spec.slice.json` is saved with sorted keys, and `check` has to find the
    example `fetch` did."""
    examples = {}
    for item in spec["paths"].values():
        for method, op in item.items():
            if method not in HTTP_METHODS:
                continue
            for code, response in sorted(op.get("responses", {}).items()):
                media = response.get("content", {}).get("application/json", {})
                example = media.get("example")
                if example is None and media.get("examples"):
                    example = media["examples"][min(media["examples"])].get("value")
                if code.startswith("2") and example is not None:
                    examples[op["operationId"]] = decoded_example(example)
                    break
    return examples


def write_json(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as f:
        json.dump(value, f, indent=2, sort_keys=True, ensure_ascii=False)
        f.write("\n")


def download(source: dict, crate: Path) -> bytes:
    """The spec at `source["url"]`, or at `source["path"]` relative to the crate,
    refused unless it matches the pinned sha256."""
    if ("url" in source) == ("path" in source):
        sys.exit("a spec in connector.yaml names exactly one of `url` and `path`")
    if "path" in source:
        where = source["path"]
        raw = (crate / where).read_bytes()
    else:
        where = source["url"]
        # Some vendor CDNs (Zendesk's) refuse urllib's default `Python-urllib` agent.
        request = urllib.request.Request(where, headers={"User-Agent": "runtara-connector-gen"})
        with urllib.request.urlopen(request) as response:
            raw = response.read()
    digest = hashlib.sha256(raw).hexdigest()
    if digest != source["sha256"]:
        sys.exit(
            f"{where} changed: sha256 is {digest}, connector.yaml pins {source['sha256']}.\n"
            "Review the change, update the pin, then fetch again."
        )
    return raw


def source_spec(source: dict, crate: Path) -> dict:
    """The OpenAPI document of one source: its spec as pinned, or what a spec
    of another `format` describes, converted. `wordpress`: the index a
    WordPress site serves of a REST namespace (`wordpress_source.py`)."""
    spec = load_spec(download(source, crate))
    kind = source.get("format", "openapi")
    if kind == "wordpress":
        import wordpress_source

        return wordpress_source.openapi_spec(spec)
    if kind != "openapi":
        sys.exit(f"spec format `{kind}` is not one of `openapi` and `wordpress`")
    return spec


def fetch(crate: Path) -> None:
    config = load_config(crate)
    if "graphql" in config:
        import graphql_source

        spec, queries = graphql_source.openapi_spec(config, crate)
        sliced = slice_specs([(spec_sources(config)[0], spec)], config, queries)
    else:
        sliced = slice_specs([(source, source_spec(source, crate)) for source in spec_sources(config)], config)
    describe_fields(sliced, config.get("labels") or {})
    write_json(crate / "spec.slice.json", sliced)
    fixtures = crate / "tests" / "fixtures"
    for stale in fixtures.glob("*.json") if fixtures.exists() else []:
        stale.unlink()
    for operation_id, example in response_examples(sliced).items():
        write_json(fixtures / f"{operation_id}.json", example)
    print(f"{crate / 'spec.slice.json'}: {len(operation_ids(config))} operations")


# ---------------------------------------------------------------------------
# generate / check
# ---------------------------------------------------------------------------


def generator_cli() -> str:
    candidates = [
        os.environ.get("OPENAPI_GENERATOR_CLI"),
        str(TOOL_DIR / ".venv" / "bin" / "openapi-generator-cli"),
        shutil.which("openapi-generator-cli"),
    ]
    for candidate in candidates:
        if candidate and Path(candidate).exists():
            return candidate
    sys.exit("openapi-generator-cli not found; see scripts/connector_gen/README.md")


def integration_ids(agent: dict) -> list:
    """`integration_id` names one connection type, or a list of them."""
    ids = agent["integration_id"]
    return [ids] if isinstance(ids, str) else list(ids)


def rate_limited(agent: dict) -> bool:
    """`rate_limited: true` says the vendor limits how fast requests may come.
    Every generated capability is marked so, and a step of one is retried five
    times by default instead of three."""
    value = agent.get("rate_limited", False)
    if not isinstance(value, bool):
        sys.exit(f"agent.rate_limited in connector.yaml is true or false, not {value!r}")
    return value


def parameter_name_mappings(sliced: dict) -> dict:
    """`page[size]` would become the Rust field
    `page_left_square_bracket_size_right_square_bracket`; name it `page_size`.
    Zoho's `type__s` would stay `type__s`, which is not snake case; name it
    `type_s`. The step input keeps the wire name."""
    names = set()

    def visit(node):
        if isinstance(node.get("name"), str) and node.get("in") in ("path", "query", "header"):
            names.add(node["name"])

    walk_schema(sliced, visit)
    return {
        name: re.sub(r"[^A-Za-z0-9]+", "_", name).strip("_").lower()
        for name in sorted(names) if re.search(r"[\[\]]|[A-Za-z0-9]__+[A-Za-z0-9]", name)
    }


def property_name_mappings(sliced: dict) -> dict:
    """Zoho's `status_reason__s` would become the Rust field `status_reason__s`,
    which is not snake case; name it `status_reason_s`. The wire name stays."""
    names = set()

    def visit(node):
        if isinstance(node.get("properties"), dict):
            names.update(name for name in node["properties"] if isinstance(name, str))

    walk_schema(sliced, visit)
    mappings = {}
    for name in sorted(names):
        snake = re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", name).lower()
        if re.search(r"[a-z0-9]__+[a-z0-9]", snake):
            mappings[name] = re.sub(r"_+", "_", snake).strip("_")
    return mappings


def nullable_as_type_lists(sliced: dict) -> dict:
    """A copy of a 3.1 slice with each `nullable: true` beside a single `type`
    written as 3.1 writes it, `type: [<type>, "null"]`."""
    copied = copy.deepcopy(sliced)

    def visit(node):
        if isinstance(node, list):
            for value in node:
                visit(value)
        elif isinstance(node, dict):
            if node.get("nullable") is True and isinstance(node.get("type"), str):
                node["type"] = [node["type"], "null"]
                del node["nullable"]
            for value in node.values():
                visit(value)

    visit(copied)
    return copied


def custom_capabilities(config: dict) -> list:
    """`custom_capabilities` in connector.yaml: capabilities written by hand in
    the crate's `src/custom.rs`, for work one generated operation cannot do
    (several calls in one step). Each names its function, its input struct and
    the output structs `custom.rs` declares; the template adds them to the
    agent's metadata and its component export beside the generated ones."""
    entries = config.get("custom_capabilities") or []
    if not isinstance(entries, list):
        sys.exit("custom_capabilities in connector.yaml is a list of `function`, `input` and `outputs`")
    capabilities, functions = [], set()
    for entry in entries:
        if not isinstance(entry, dict) or not {"function", "input"} <= set(entry) \
                or set(entry) - {"function", "input", "outputs"}:
            sys.exit(f"custom_capabilities entry {entry!r} names `function` and `input`, "
                     "and optionally `outputs`")
        outputs = entry.get("outputs") or []
        if not isinstance(outputs, list):
            sys.exit(f"custom_capabilities: the outputs of `{entry['function']}` are a list")
        for name in (entry["function"], entry["input"], *outputs):
            if not isinstance(name, str) or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name) \
                    or name in RUST_KEYWORDS:
                sys.exit(f"custom_capabilities: `{name}` is no Rust name")
        if entry["function"] in functions:
            sys.exit(f"custom_capabilities lists `{entry['function']}` twice")
        functions.add(entry["function"])
        capabilities.append({
            "function": entry["function"],
            "metaName": entry["function"].upper(),
            "input": entry["input"],
            "outputs": outputs,
            # As `#[capability]` names it when the function sets no `id`.
            "id": entry["function"].replace("_", "-"),
        })
    return capabilities


def check_custom_ids(text: str, capabilities: list) -> None:
    """A hand-written capability's id must not be a generated one's: the agent
    would export two capabilities under one id. The generated ids are read from
    the rendered file, where the template writes each right after the module:
    `module = "...", id = "..."`, on one line or on two as rustfmt lays the
    attribute out. (`agent_component!` also refuses two equal ids when the crate
    is compiled, including one a hand-written capability sets itself.)"""
    generated = set(re.findall(r'\bmodule = "[^"]*",\s*id = "([^"]+)"', text))
    for capability in capabilities:
        if capability["id"] in generated:
            sys.exit(f"custom_capabilities: `{capability['function']}` is the capability "
                     f"`{capability['id']}`, which a generated operation already is; rename it")


def check_custom_type_names(text: str, capabilities: list) -> None:
    """A hand-written input or output struct must not be named like a generated
    one. The agent's metadata keys its input and output types by name, and the
    hand-written entries come last, so the struct in `custom.rs` would replace
    the generated type's fields for every capability that uses it. It compiles
    all the same: the two structs live in different modules. The generated
    names are read from the rendered registries, `("Name", &__INPUT_META_Name`;
    a hand-written entry reads `&crate::custom::__INPUT_META_`."""
    for kind, names in (("input", [c["input"] for c in capabilities]),
                        ("output", [n for c in capabilities for n in c["outputs"]])):
        meta = kind.upper()
        generated = set(re.findall(rf'"(\w+)",\s*&__{meta}_META_\w+ as &{kind.title()}TypeMeta', text))
        for name in names:
            if name in generated:
                sys.exit(f"custom_capabilities: the {kind} struct `{name}` is named like a generated "
                         f"{kind} type, whose fields it would replace in the agent's metadata; "
                         "rename it in custom.rs")


def form_bodies_as_json(sliced: dict) -> tuple:
    """A copy of `sliced` with `x-runtara-form-body` request bodies labeled
    `application/json` for openapi-generator's Rust parser, and whether any
    changed. `spec.slice.json` keeps `application/x-www-form-urlencoded`, and
    the template emits `form_body` / `form` from `x-runtara-form-body` so every
    field-flattening and label feature works identically to JSON bodies."""
    changed = False
    copied = copy.deepcopy(sliced)

    def rewrite_body(body):
        nonlocal changed
        if not isinstance(body, dict) or not body.get("x-runtara-form-body"):
            return
        content = body.get("content")
        if not isinstance(content, dict):
            return
        form_entries = [(k, v) for k, v in content.items() if is_form(k)]
        if not form_entries:
            return
        body["content"] = {"application/json": form_entries[0][1]}
        changed = True

    for item in copied.get("paths", {}).values():
        for method, op in item.items():
            if method in HTTP_METHODS:
                rewrite_body(op.get("requestBody"))
    for body in (copied.get("components") or {}).get("requestBodies", {}).values():
        rewrite_body(body)
    return copied, changed


def render(crate: Path) -> str:
    """Render `generated.rs` for `crate` and return its rustfmt-ed text."""
    config = load_config(crate)
    agent = config["agent"]
    custom = custom_capabilities(config)
    sliced = json.loads((crate / "spec.slice.json").read_text())
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp) / "out"
        out.mkdir()
        # `fetch` writes a nullable field as `nullable: true`, which
        # openapi-generator ignores in a 3.1 document: there it is handed the
        # 3.1 form, a type list with "null". It parses no 3.2 document, and a
        # 3.2 slice uses nothing 3.1 lacks (`check_openapi_version`), so one is
        # handed over as 3.1. Form-encoded bodies are handed over as JSON while
        # keeping `x-runtara-form-body` so the template renders `form_body`.
        spec_path = crate / "spec.slice.json"
        handed = None
        version = str(sliced.get("openapi", ""))
        if version.startswith(("3.1", "3.2")):
            handed = nullable_as_type_lists(sliced)
            if version.startswith("3.2"):
                handed["openapi"] = "3.1.0"
        candidate, has_form = form_bodies_as_json(handed or sliced)
        if has_form:
            handed = candidate
        # A plain sentence for people, beside the description AI agents read.
        candidate = copy.deepcopy(handed or sliced)
        if plain_summaries(candidate, config.get("summaries") or {}):
            handed = candidate
        if handed is not None:
            spec_path = Path(tmp) / "spec.slice.json"
            spec_path.write_text(json.dumps(handed))
        # Only the single generated file is wanted from the run.
        (out / ".openapi-generator-ignore").write_text("*\n**/*\n!src/generated.rs\n")
        config_path = Path(tmp) / "config.json"
        config_path.write_text(json.dumps({
            "generatorName": "rust",
            "templateDir": str(TEMPLATE_DIR),
            "files": {
                "generated.rs.mustache": {
                    "templateType": "SupportingFiles",
                    "destinationFilename": "src/generated.rs",
                },
            },
            "additionalProperties": {
                "agentId": agent["id"],
                "agentName": clean_text(agent["name"]),
                "agentDescription": clean_text(agent["description"]),
                "integrationIds": integration_ids(agent),
                "integrationIdList": ",".join(integration_ids(agent)),
                "errorPrefix": agent["error_prefix"],
                "rateLimited": rate_limited(agent),
                "customCapabilities": custom,
                "customOutputs": list(dict.fromkeys(name for c in custom for name in c["outputs"])),
            },
            "typeMappings": TYPE_MAPPINGS,
            "parameterNameMappings": parameter_name_mappings(sliced),
            "nameMappings": property_name_mappings(sliced),
        }))
        result = subprocess.run(
            [generator_cli(), "generate", "-c", str(config_path),
             "-i", str(spec_path), "-o", str(out)],
            capture_output=True, text=True,
        )
        generated = out / "src" / "generated.rs"
        if result.returncode != 0 or not generated.exists():
            sys.exit(f"openapi-generator failed:\n{result.stdout}\n{result.stderr}")
        # Run from the repository so rust-toolchain.toml picks the rustfmt
        # that `cargo fmt --check` uses.
        subprocess.run(["rustfmt", "--edition", "2024", str(generated)], cwd=REPO_ROOT, check=True)
        text = generated.read_text()
        check_custom_ids(text, custom)
        check_custom_type_names(text, custom)
        return text


def generate(crate: Path) -> None:
    target = crate / "src" / "generated.rs"
    target.write_text(render(crate))
    print(f"wrote {target}")


def drift(crate: Path) -> list:
    """What no longer matches `spec.slice.json`, short of re-downloading the spec."""
    config = load_config(crate)
    sliced = json.loads((crate / "spec.slice.json").read_text())
    problems = []

    names = operation_names(config)
    listed = {names.get(op, op) for op in operation_ids(config)}
    sliced_ops = {
        op["operationId"]
        for item in sliced["paths"].values()
        for method, op in item.items()
        if method in HTTP_METHODS
    }
    if listed != sliced_ops:
        problems.append(
            f"connector.yaml operations {sorted(listed - sliced_ops)} are not in spec.slice.json "
            f"and {sorted(sliced_ops - listed)} are not in connector.yaml"
        )

    expected_selectors = {
        names.get(op_id, op_id): (f"{sel[0].upper()} {sel[1]}" if sel is not None else None)
        for source in spec_sources(config)
        for op_id, sel in (operation_entry(op) for op in source["operations"])
    }
    actual_selectors = {
        op["operationId"]: op.get("x-runtara-selector")
        for item in sliced["paths"].values()
        for method, op in item.items()
        if method in HTTP_METHODS
    }
    for op_id, expected in expected_selectors.items():
        if op_id in actual_selectors and actual_selectors[op_id] != expected:
            problems.append(
                f"operation `{op_id}` selector is {actual_selectors[op_id]!r} in spec.slice.json, "
                f"connector.yaml sets {expected!r}"
            )

    expected_endpoints = {
        names.get(op_id, op_id): source.get("endpoint")
        for source in spec_sources(config)
        for op_id, _ in (operation_entry(op) for op in source["operations"])
    }
    actual_endpoints = {
        op["operationId"]: op.get("x-runtara-endpoint")
        for item in sliced["paths"].values()
        for method, op in item.items()
        if method in HTTP_METHODS
    }
    for op_id, expected in expected_endpoints.items():
        if op_id in actual_endpoints and actual_endpoints[op_id] != expected:
            problems.append(
                f"operation `{op_id}` endpoint is {actual_endpoints[op_id]!r} in spec.slice.json, "
                f"connector.yaml sets {expected!r}"
            )

    expected_prefixes = {
        names.get(op_id, op_id): (
            source["connection_path_prefix"]
            if "connection_path_prefix" in source
            else config.get("connection_path_prefix")
        )
        for source in spec_sources(config)
        for op_id, _ in (operation_entry(op) for op in source["operations"])
    }
    has_prefix_metadata = any(
        "x-runtara-connection-path-prefix" in op
        for item in sliced["paths"].values()
        for method, op in item.items()
        if method in HTTP_METHODS
    )
    for path, item in sliced["paths"].items():
        for method, op in item.items():
            if method not in HTTP_METHODS:
                continue
            op_id = op["operationId"]
            if op_id not in expected_prefixes:
                continue
            expected = expected_prefixes[op_id]
            if has_prefix_metadata:
                actual_prefix = op.get("x-runtara-connection-path-prefix")
                if actual_prefix != expected:
                    problems.append(
                        f"operation `{op_id}` connection_path_prefix is {actual_prefix!r} in spec.slice.json, "
                        f"connector.yaml sets {expected!r}"
                    )
            elif expected is not None:
                if not _valid_path_prefix(expected):
                    problems.append(
                        f"operation `{op_id}` connection_path_prefix {expected!r} is invalid"
                    )
                    continue
                rest = path[len(expected):]
                param_names = set(re.findall(r"\{([^{}]+)\}", expected))
                declared_path_params = {
                    deref(sliced, parameter).get("name")
                    for owner in (item, op)
                    for parameter in owner.get("parameters") or []
                    if deref(sliced, parameter).get("in") == "path"
                }
                if (path.startswith(expected) and rest[:1] in ("", "/")) or (param_names & declared_path_params):
                    problems.append(
                        f"operation `{op_id}` path `{path}` was not sliced with "
                        f"connection_path_prefix {expected!r}"
                    )

    applied = set()
    walk_schema(sliced, lambda node: applied.add(node.get("x-runtara-label")))
    for name, label in (config.get("labels") or {}).items():
        if clean_text(label) not in applied:
            problems.append(f"label override `{name}: {label}` is not in spec.slice.json")

    applied_input_names = set()
    walk_schema(sliced, lambda node: applied_input_names.add(node.get(INPUT_NAME)))
    configured_input_names = config.get("input_names") or {}
    if not isinstance(configured_input_names, dict):
        problems.append("input_names in connector.yaml is not a mapping")
    else:
        for wire, name in configured_input_names.items():
            if name not in applied_input_names:
                problems.append(f"input_names override `{wire}: {name}` is not in spec.slice.json")

    fixtures = crate / "tests" / "fixtures"
    actual = {p.stem: json.loads(p.read_text()) for p in fixtures.glob("*.json")} if fixtures.exists() else {}
    if actual != response_examples(sliced):
        problems.append("tests/fixtures do not match the response examples in spec.slice.json")
    if "graphql" in config:
        import graphql_source

        problems += graphql_source.document_drift(config, crate, sliced)
    return problems


def check(crates: list) -> None:
    failed = []
    for crate in crates:
        for problem in drift(crate):
            failed.append(f"{crate}: {problem} (run `fetch`)")
        target = crate / "src" / "generated.rs"
        expected = render(crate)
        actual = target.read_text() if target.exists() else ""
        if actual != expected:
            failed.append(f"{target} is stale or edited by hand (run `generate`)")
            diff = difflib.unified_diff(
                actual.splitlines(keepends=True), expected.splitlines(keepends=True),
                fromfile=f"{target} (committed)", tofile=f"{target} (regenerated)",
            )
            sys.stdout.writelines(list(diff)[:200])
    if failed:
        sys.exit("\n".join(failed))
    print(f"{len(crates)} connector(s) up to date")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("fetch", "generate"):
        commands.add_parser(name).add_argument("crate", type=Path)
    commands.add_parser("check").add_argument("crates", type=Path, nargs="+")
    args = parser.parse_args()

    if args.command == "fetch":
        fetch(args.crate.resolve())
    elif args.command == "generate":
        generate(args.crate.resolve())
    else:
        check([crate.resolve() for crate in args.crates])


if __name__ == "__main__":
    main()
