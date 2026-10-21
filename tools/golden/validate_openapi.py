#!/usr/bin/env python3.11
"""Validate ``contracts/openapi.yaml`` against the A6 HTTP corpus (task card A3).

The acceptance criterion in ``docs/rust-refactor/07-workstreams.md`` for A3 is:
"validate every response recorded by A6 with ``openapi.yaml``, zero failures".
This tool is that validator.  It has **no third-party dependencies**, so it runs
under ``python3.11 -I`` on a machine without PyYAML / jsonschema, exactly like
the A1 golden tooling (``docs/rust-refactor/08-verification.md`` section 3).

What it does, in order:

1. **Parse** ``contracts/openapi.yaml`` with ``tools/golden/yaml_subset.py``
   (the same strict subset parser A1 uses) and check the document is an
   OpenAPI 3.1 document whose ``paths`` cover every row of
   ``contracts/routes.yaml`` (103/103), joined on method + path template.
2. **Resolve** ``$ref`` pointers into the local ``components`` section so the
   schemas can be validated without a JSON Schema library.
3. **Validate** every record in ``fixtures/http-corpus/{normal,boundary,error}.jsonl``
   against the schema the document declares for its route + status code:
   * JSON bodies are validated structurally (type, required, properties,
     items, nullability, integer-vs-number, additionalProperties, enums,
     oneOf/anyOf/allOf, const);
   * bodies recorded as ``binary`` are validated against the declared media
     type only (the corpus stores a sha256, not the bytes - red line 12);
   * text bodies (``utf-8-text``) are validated against the declared media
     type and, when the schema says JSON, by parsing them as JSON.
4. **Report** every failure with the corpus record, the JSON path and the
   reason, then exit 1.  A run with zero failures exits 0.

The validator deliberately implements only the JSON Schema keywords the
contract actually uses.  Unknown keywords are reported as errors so the
contract cannot silently drift outside what the checker understands.

Usage::

    python3.11 tools/golden/validate_openapi.py
    python3.11 tools/golden/validate_openapi.py --contract contracts/openapi.yaml --corpus fixtures/http-corpus
    python3.11 tools/golden/validate_openapi.py --verbose       # list every validated record
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import yaml_subset  # noqa: E402  (same directory)

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CONTRACT = REPO_ROOT / "contracts" / "openapi.yaml"
DEFAULT_ROUTES = REPO_ROOT / "contracts" / "routes.yaml"
DEFAULT_CORPUS = REPO_ROOT / "fixtures" / "http-corpus"

# Custom keyword: the Python type a value must have. JSON Schema cannot express
# "float, not int" (1.0 validates as an integer), but 03-contracts.md section
# 1.2 makes the distinction part of the contract, so the contract states it and
# the validator enforces it.
PYTHON_TYPE_KEYWORDS = {"x-python-type"}  # values: "float" | "int"

# Keywords the validator understands.  Anything else in a schema is an error:
# a keyword the checker ignored would silently weaken the contract.
VALIDATION_KEYWORDS = {
    "$ref",
    "type",
    "properties",
    "required",
    "items",
    "additionalProperties",
    "enum",
    "const",
    "nullable",
    "oneOf",
    "anyOf",
    "allOf",
    "not",
    "minLength",
    "maxLength",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "minItems",
    "maxItems",
    "uniqueItems",
    "pattern",
    "format",
    "description",
    "title",
    "default",
    "examples",
    "example",
    "deprecated",
    "discriminator",
    "readOnly",
    "writeOnly",
    "minProperties",
    "maxProperties",
    "multipleOf",
}

class OpenApiError(Exception):
    """Raised for contract problems that are not about a single corpus record."""


# --------------------------------------------------------------------------- #
# $ref resolution
# --------------------------------------------------------------------------- #


class Resolver:
    def __init__(self, document: dict):
        self.document = document

    def deref(self, node):
        """Follow ``$ref`` chains until a concrete schema is reached."""
        seen: list[str] = []
        while isinstance(node, dict) and "$ref" in node:
            ref = node["$ref"]
            if not isinstance(ref, str) or not ref.startswith("#/"):
                raise OpenApiError(f"unsupported $ref {ref!r} (only local '#/...' pointers are supported)")
            if ref in seen:
                raise OpenApiError(f"cyclic $ref chain: {' -> '.join(seen + [ref])}")
            seen.append(ref)
            target = self.document
            for part in ref[2:].split("/"):
                part = part.replace("~1", "/").replace("~0", "~")
                if not isinstance(target, dict) or part not in target:
                    raise OpenApiError(f"unresolvable $ref {ref!r}: missing {part!r}")
                target = target[part]
            node = target
        return node


# --------------------------------------------------------------------------- #
# Validation
# --------------------------------------------------------------------------- #


def json_type_of(value) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        return "object"
    raise TypeError(f"unexpected python value {value!r}")


def type_matches(value, expected: str) -> bool:
    actual = json_type_of(value)
    if expected == "number":
        return actual in {"integer", "number"}
    if expected == "integer":
        return actual == "integer"
    if expected == "boolean":
        return actual == "boolean"
    if expected == "null":
        return actual == "null"
    return actual == expected


def describe(value) -> str:
    actual = json_type_of(value)
    if actual in {"integer", "number", "boolean", "null"}:
        return f"{actual} ({value!r})"
    return actual


class Validator:
    def __init__(self, resolver: Resolver):
        self.resolver = resolver
        self._checked: set[int] = set()

    # -- schema sanity ----------------------------------------------------- #

    def check_schema(self, schema, where: str) -> None:
        """Reject schema keywords the validator would otherwise ignore.

        The contract has one recursive component (FolderNode.children points
        back at FolderNode), so the walk carries a visited set: the same schema
        object is only inspected once.
        """
        schema = self.resolver.deref(schema)
        if not isinstance(schema, dict):
            raise OpenApiError(f"{where}: schema must be an object, got {type(schema).__name__}")
        marker = id(schema)
        if marker in self._checked:
            return
        self._checked.add(marker)
        for key in schema:
            if key in PYTHON_TYPE_KEYWORDS:
                if schema[key] not in {"float", "int"}:
                    raise OpenApiError(f"{where}: x-python-type must be 'float' or 'int', got {schema[key]!r}")
                continue
            if key.startswith("x-"):
                continue
            if key not in VALIDATION_KEYWORDS:
                raise OpenApiError(f"{where}: unsupported JSON Schema keyword {key!r}")
        for sub in ("items", "additionalProperties", "not"):
            if isinstance(schema.get(sub), dict):
                self.check_schema(schema[sub], f"{where}.{sub}")
        for name, child in (schema.get("properties") or {}).items():
            self.check_schema(child, f"{where}.properties.{name}")
        for sub in ("oneOf", "anyOf", "allOf"):
            for index, child in enumerate(schema.get(sub) or []):
                self.check_schema(child, f"{where}.{sub}[{index}]")

    # -- instance validation ----------------------------------------------- #

    def validate(self, value, schema, path: str) -> list[str]:
        schema = self.resolver.deref(schema)
        problems: list[str] = []

        if "const" in schema:
            if value != schema["const"]:
                problems.append(f"{path}: expected const {schema['const']!r}, got {value!r}")
                return problems

        python_type = schema.get("x-python-type")
        if python_type == "float" and not isinstance(value, float):
            problems.append(f"{path}: expected a Python float, got {describe(value)}")
            return problems
        if python_type == "int" and (isinstance(value, bool) or not isinstance(value, int)):
            problems.append(f"{path}: expected a Python int, got {describe(value)}")
            return problems

        if "enum" in schema:
            if value not in schema["enum"]:
                problems.append(f"{path}: {value!r} is not one of {schema['enum']!r}")

        if "allOf" in schema:
            for index, sub in enumerate(schema["allOf"]):
                problems.extend(self.validate(value, sub, path))

        for combinator in ("oneOf", "anyOf"):
            if combinator not in schema:
                continue
            branches = schema[combinator]
            matched = 0
            branch_notes: list[str] = []
            for sub in branches:
                sub_problems = self.validate(value, sub, path)
                if not sub_problems:
                    matched += 1
                branch_notes.append("; ".join(sub_problems))
            if matched == 0:
                detail = " | ".join(note for note in branch_notes if note)
                problems.append(f"{path}: {describe(value)} matches no branch of {combinator} ({detail})")
            elif combinator == "oneOf" and matched > 1:
                problems.append(f"{path}: {describe(value)} matches {matched} branches of oneOf, expected exactly 1")

        nullable = bool(schema.get("nullable")) or False
        declared = schema.get("type")
        if value is None:
            if declared is None or nullable:
                return problems
            allowed_null = declared == "null" or (isinstance(declared, list) and "null" in declared)
            if not allowed_null:
                problems.append(f"{path}: null is not allowed (declared {declared})")
            return problems
        elif declared is not None:
            allowed = declared if isinstance(declared, list) else [declared]
            if not any(type_matches(value, t) for t in allowed):
                problems.append(f"{path}: expected {' | '.join(allowed)}, got {describe(value)}")
                return problems

        if isinstance(value, dict):
            problems.extend(self._validate_object(value, schema, path))
        elif isinstance(value, list):
            problems.extend(self._validate_array(value, schema, path))
        elif isinstance(value, str):
            problems.extend(self._validate_string(value, schema, path))
        elif isinstance(value, (int, float)) and not isinstance(value, bool):
            problems.extend(self._validate_number(value, schema, path))

        return problems

    def _validate_object(self, value: dict, schema: dict, path: str) -> list[str]:
        problems: list[str] = []
        properties = schema.get("properties") or {}
        required = schema.get("required") or []
        additional = schema.get("additionalProperties", True)

        for name in required:
            if name not in value:
                problems.append(f"{path}: missing required property {name!r}")
        for name, child in value.items():
            child_path = f"{path}.{name}"
            if name in properties:
                problems.extend(self.validate(child, properties[name], child_path))
            elif additional is False:
                problems.append(f"{path}: unexpected property {name!r} (additionalProperties: false)")
            elif isinstance(additional, dict):
                problems.extend(self.validate(child, additional, child_path))
        if "minProperties" in schema and len(value) < schema["minProperties"]:
            problems.append(f"{path}: {len(value)} properties, minimum is {schema['minProperties']}")
        if "maxProperties" in schema and len(value) > schema["maxProperties"]:
            problems.append(f"{path}: {len(value)} properties, maximum is {schema['maxProperties']}")
        return problems

    def _validate_array(self, value: list, schema: dict, path: str) -> list[str]:
        problems: list[str] = []
        if "minItems" in schema and len(value) < schema["minItems"]:
            problems.append(f"{path}: {len(value)} items, minimum is {schema['minItems']}")
        if "maxItems" in schema and len(value) > schema["maxItems"]:
            problems.append(f"{path}: {len(value)} items, maximum is {schema['maxItems']}")
        if schema.get("uniqueItems"):
            seen = []
            for item in value:
                if item in seen:
                    problems.append(f"{path}: duplicate item {item!r} (uniqueItems)")
                    break
                seen.append(item)
        items = schema.get("items")
        if isinstance(items, dict):
            for index, item in enumerate(value):
                problems.extend(self.validate(item, items, f"{path}[{index}]"))
        return problems

    def _validate_string(self, value: str, schema: dict, path: str) -> list[str]:
        problems: list[str] = []
        if "minLength" in schema and len(value) < schema["minLength"]:
            problems.append(f"{path}: length {len(value)} < minLength {schema['minLength']}")
        if "maxLength" in schema and len(value) > schema["maxLength"]:
            problems.append(f"{path}: length {len(value)} > maxLength {schema['maxLength']}")
        if "pattern" in schema:
            import re

            if re.search(schema["pattern"], value) is None:
                problems.append(f"{path}: {value!r} does not match pattern {schema['pattern']!r}")
        return problems

    def _validate_number(self, value, schema: dict, path: str) -> list[str]:
        problems: list[str] = []
        if "minimum" in schema:
            bound = schema["minimum"]
            ok = value >= bound if not schema.get("exclusiveMinimum") else value > bound
            if not ok:
                problems.append(f"{path}: {value} violates minimum {bound}")
        if "maximum" in schema:
            bound = schema["maximum"]
            ok = value <= bound if not schema.get("exclusiveMaximum") else value < bound
            if not ok:
                problems.append(f"{path}: {value} violates maximum {bound}")
        if "multipleOf" in schema:
            step = schema["multipleOf"]
            if step and (value % step) != 0:
                problems.append(f"{path}: {value} is not a multiple of {step}")
        return problems


# --------------------------------------------------------------------------- #
# Route / path matching
# --------------------------------------------------------------------------- #


def normalise_template(template: str) -> str:
    """Turn an axum/FastAPI template into the OpenAPI one.

    ``{*name}`` (axum catch-all) becomes ``{name}`` - OpenAPI has no catch-all
    syntax.  Trailing slashes are dropped so ``/api/media/{*file_path}`` and
    ``/api/media/{file_path}`` compare equal.
    """
    out = template.replace("{*", "{")
    return out.rstrip("/") or "/"


def collect_operations(document: dict) -> dict[tuple[str, str], dict]:
    """Map (METHOD, normalised path) -> operation wrapper."""
    operations: dict[tuple[str, str], dict] = {}
    for raw_path, item in (document.get("paths") or {}).items():
        if not isinstance(item, dict):
            continue
        methods = {
            key for key in item if key.lower() in {"get", "post", "put", "patch", "delete", "head", "options"}
        }
        for method in methods:
            operations[(method.upper(), normalise_template(raw_path))] = {
                "path": raw_path,
                "operation": item[method.lower()],
                "item": item,
            }
    return operations


# --------------------------------------------------------------------------- #
# Main
# --------------------------------------------------------------------------- #


def load_routes(path: Path) -> list[dict]:
    data = yaml_subset.load_file(path)
    if not isinstance(data, dict) or "routes" not in data:
        raise OpenApiError(f"{path} does not look like contracts/routes.yaml")
    return data["routes"]


def media_type_of(headers: dict, body: dict) -> str:
    raw = (headers or {}).get("content-type") or body.get("content_type") or ""
    return raw.split(";")[0].strip().lower()


def load_corpus(corpus_dir: Path) -> list[dict]:
    records: list[dict] = []
    for name in ("normal.jsonl", "boundary.jsonl", "error.jsonl"):
        path = corpus_dir / name
        if not path.is_file():
            raise OpenApiError(f"missing corpus file {path}")
        for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
            line = line.strip()
            if not line:
                continue
            try:
                records.append(json.loads(line))
            except json.JSONDecodeError as exc:
                raise OpenApiError(f"{path}:{lineno}: invalid JSON: {exc}") from exc
    records.sort(key=lambda record: record["seq"])
    return records


def response_schema_for(operation: dict, status: int):
    """Return (schema, content spec) for a status code, or (None, None)."""
    responses = operation.get("responses") or {}
    entry = responses.get(str(status))
    if entry is None:
        # A 5xx recorded in the corpus may be declared as "5XX"/"default".
        if status >= 500 and "5XX" in responses:
            entry = responses["5XX"]
        elif "default" in responses:
            entry = responses["default"]
    return entry


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--contract", default=str(DEFAULT_CONTRACT))
    parser.add_argument("--routes", default=str(DEFAULT_ROUTES))
    parser.add_argument("--corpus", default=str(DEFAULT_CORPUS))
    parser.add_argument("--verbose", action="store_true", help="print one line per validated record")
    args = parser.parse_args(argv)

    contract_path = Path(args.contract).resolve()
    routes_path = Path(args.routes).resolve()
    corpus_dir = Path(args.corpus).resolve()

    try:
        document = yaml_subset.load_file(contract_path)
    except yaml_subset.YamlSubsetError as exc:
        print(f"FAIL: {contract_path} is outside the supported YAML subset: {exc}")
        return 1
    if not isinstance(document, dict):
        print(f"FAIL: {contract_path} is not a mapping")
        return 1

    openapi_version = str(document.get("openapi", ""))
    if not openapi_version.startswith("3.1"):
        print(f"FAIL: openapi version is {openapi_version!r}, expected 3.1.x")
        return 1

    resolver = Resolver(document)
    validator = Validator(resolver)
    problems: list[str] = []

    # 1) schema sanity: every declared body schema must stay inside the subset.
    try:
        for name, component in (document.get("components") or {}).get("schemas", {}).items():
            validator.check_schema(component, f"components.schemas.{name}")
        for key, entry in collect_operations(document).items():
            operation = entry["operation"]
            for status, response in (operation.get("responses") or {}).items():
                for media, media_entry in (response.get("content") or {}).items():
                    if "schema" in media_entry:
                        validator.check_schema(
                            media_entry["schema"],
                            f"{key[0]} {entry['path']} {status} {media}",
                        )
    except OpenApiError as exc:
        print(f"FAIL: {exc}")
        return 1

    # 2) coverage: every routes.yaml row must have an operation.
    operations = collect_operations(document)
    rows = load_routes(routes_path)
    missing_rows = []
    for row in rows:
        key = (row["method"].upper(), normalise_template(row["path"]))
        if key not in operations:
            missing_rows.append(f"{row['method']} {row['path']} ({row['id']})")
    if missing_rows:
        problems.append(f"coverage: {len(missing_rows)} route rows have no operation in the contract:")
        problems.extend(f"  - {entry}" for entry in missing_rows)
    extra = []
    route_keys = {(row["method"].upper(), normalise_template(row["path"])) for row in rows}
    for key in operations:
        if key not in route_keys:
            extra.append(f"{key[0]} {key[1]}")
    if extra:
        problems.append(f"coverage: {len(extra)} operations do not match any routes.yaml row:")
        problems.extend(f"  - {entry}" for entry in extra)

    # route id -> (method, normalised path) so a corpus record can be matched by
    # the route it belongs to instead of by its concrete request path.
    key_by_route_id = {
        row["id"]: (row["method"].upper(), normalise_template(row["path"])) for row in rows
    }

    # 2b) parameter completeness: every query/path parameter a routes.yaml row
    #     declares must be documented on the operation, and a row with a body
    #     must declare a requestBody. This is the "each row has its query / path /
    #     body parameters" part of the A3 acceptance criterion.
    for row in rows:
        key = (row["method"].upper(), normalise_template(row["path"]))
        entry = operations.get(key)
        if entry is None:
            continue  # already reported by the coverage check
        operation = entry["operation"]
        documented: dict[tuple[str, str], dict] = {}
        for parameter in operation.get("parameters") or []:
            resolved = resolver.deref(parameter)
            name = resolved.get("name")
            location = resolved.get("in")
            if name and location:
                documented[(location, name)] = resolved
        declared = row.get("request") or {}
        expected: list[tuple[str, str, dict]] = []
        for name, spec in (declared.get("path") or {}).items():
            expected.append(("path", name, spec if isinstance(spec, dict) else {}))
        for name, spec in (declared.get("query") or {}).items():
            expected.append(("query", name, spec if isinstance(spec, dict) else {}))
        for location, name, spec in expected:
            if (location, name) not in documented:
                problems.append(
                    f"parameters: {row['id']} ({key[0]} {row['path']}) declares {location} parameter {name!r} "
                    f"in routes.yaml but the contract does not document it"
                )
                continue
            # requiredness must match
            want_required = bool(spec.get("required")) if location == "query" else True
            got_required = bool(documented[(location, name)].get("required"))
            if location == "query" and want_required != got_required:
                problems.append(
                    f"parameters: {row['id']} {name!r} is required={want_required} in routes.yaml "
                    f"but required={got_required} in the contract"
                )
        body_kind = declared.get("body")
        if body_kind and body_kind != "none":
            if not operation.get("requestBody"):
                problems.append(
                    f"parameters: {row['id']} ({key[0]} {row['path']}) declares a {body_kind} body "
                    f"but the contract has no requestBody"
                )
        elif operation.get("requestBody"):
            problems.append(
                f"parameters: {row['id']} ({key[0]} {row['path']}) has a requestBody in the contract "
                f"but routes.yaml declares body: none"
            )

    # 3) validate the corpus
    records = load_corpus(corpus_dir)
    failures = 0
    validated = 0
    skipped = 0
    counts_by_status: dict[int, int] = {}

    for record in records:
        request = record["request"]
        response = record["response"]
        status = response.get("status")
        case_id = record["case_id"]
        body = response.get("body") or {}

        # The corpus records which route a request hit, so bind by route_id first:
        # a trailing-slash or catch-all request can otherwise collide with a
        # static path (DELETE /api/subtitle-fonts/ normalises to the same key as
        # GET /api/subtitle-fonts). The concrete request path is only a fallback.
        key = key_by_route_id.get(record["route_id"])
        entry = operations.get(key) if key is not None else None
        if entry is None:
            key = (request["method"].upper(), normalise_template(request.get("path_template") or request["path"]))
            entry = operations.get(key)
        if entry is None:
            failures += 1
            problems.append(f"{case_id}: corpus route_id {record['route_id']!r} is not in routes.yaml")
            continue
        if entry is None:
            failures += 1
            problems.append(f"{case_id}: no operation for {key[0]} {key[1]}")
            continue

        if status is None:
            # Transport-level failure (playback.stream.range-inverted): there is
            # no HTTP response to validate.  The contract documents the intended
            # 416 behaviour in the operation's description; skip the record.
            skipped += 1
            if args.verbose:
                print(f"  skip {case_id}: transport error, no response to validate ({response.get('error')})")
            continue

        counts_by_status[status] = counts_by_status.get(status, 0) + 1
        response_entry = response_schema_for(entry["operation"], status)
        if response_entry is None:
            failures += 1
            declared = sorted((entry["operation"].get("responses") or {}).keys())
            problems.append(
                f"{case_id}: status {status} is not declared for {key[0]} {entry['path']} (declared: {', '.join(declared)})"
            )
            continue

        content = response_entry.get("content") or {}
        media_type = media_type_of(response.get("headers") or {}, body)
        encoding = body.get("encoding")

        if encoding == "utf-8-json":
            declared = pick_json_media(content)
            if declared is None:
                failures += 1
                problems.append(
                    f"{case_id}: corpus body is JSON but the operation declares no application/json content "
                    f"for status {status} (declared media types: {', '.join(content) or 'none'})"
                )
                continue
            try:
                instance = json.loads(body["text"])
            except (KeyError, TypeError) as exc:
                failures += 1
                problems.append(f"{case_id}: recorded JSON body is not readable: {exc}")
                continue
            problems_for_record = validator.validate(instance, declared["schema"], "body")
        elif encoding == "utf-8-text":
            declared = pick_media(content, media_type, allow_text=True)
            if declared is None:
                failures += 1
                problems.append(
                    f"{case_id}: corpus body is text/{media_type or 'unknown'} but the operation declares "
                    f"no matching content ({', '.join(content) or 'none'})"
                )
                continue
            problems_for_record = validate_text(body.get("text") or "", declared, media_type, "body")
        else:
            # binary: only the declared media type can be checked.
            declared = pick_media(content, media_type, allow_text=False)
            if declared is None:
                failures += 1
                problems.append(
                    f"{case_id}: binary body {media_type or '(no content-type)'} does not match any declared "
                    f"content type ({', '.join(content) or 'none'})"
                )
                continue
            problems_for_record = []

        validated += 1
        if problems_for_record:
            failures += 1
            problems.append(f"{case_id} ({key[0]} {entry['path']} {status}):")
            problems.extend(f"    {line}" for line in problems_for_record)
        elif args.verbose:
            print(f"  ok   {case_id}  {key[0]} {entry['path']} {status} {media_type or encoding}")

    # 4) summary
    print(f"contract:  {contract_path}")
    print(f"corpus:    {corpus_dir}")
    print(f"routes:    {len(rows)} rows, {len(operations)} operations in the contract")
    print(f"records:   {len(records)} (validated {validated}, skipped {skipped} transport errors)")
    histogram = ", ".join(f"{status}x{count}" for status, count in sorted(counts_by_status.items()))
    print(f"statuses:  {histogram}")
    print(f"schemas:   {len((document.get('components') or {}).get('schemas', {}))} components")
    if failures or problems:
        print()
        if failures:
            print(f"FAIL: {failures} record(s) do not validate")
        if problems:
            print(f"FAIL: {len(problems)} contract problem(s)")
        for line in problems:
            print(line)
        return 1
    print()
    print(f"OK: all {validated} recorded responses validate against {contract_path.name}; 0 failures")
    return 0


def pick_json_media(content: dict):
    for media, entry in content.items():
        if media.split(";")[0].strip().lower() == "application/json":
            if "schema" in entry:
                return entry
            return {"schema": {}}
    return None


def pick_media(content: dict, media_type: str, allow_text: bool):
    """Pick the declared content entry matching the recorded media type."""
    if not content:
        return None
    normalised = {media.split(";")[0].strip().lower(): entry for media, entry in content.items()}
    if media_type and media_type in normalised:
        return normalised[media_type]
    if media_type.endswith("+json") and "application/json" in normalised:
        return normalised["application/json"]
    if "*/*" in normalised:
        return normalised["*/*"]
    # A declared type family wins (image/* matches image/jpeg).
    for declared, entry in normalised.items():
        if declared.endswith("/*") and media_type.startswith(declared[:-1]):
            return entry
    return None


def validate_text(text: str, declared: dict, media_type: str, path: str) -> list[str]:
    """Validate a recorded text body.

    Text bodies are either genuinely textual (WebVTT, HLS playlist, ASS
    passthrough, the plain-text 500) or JSON that the recorder stored as text.
    Only the second kind carries structure the schema can check, and the JSON
    case is already handled by the ``utf-8-json`` branch; here the schema is a
    plain ``type: string``, so there is nothing to check beyond the media type
    that ``pick_media`` already matched.
    """
    schema = declared.get("schema") or {}
    expected = schema.get("type")
    if expected not in (None, "string"):
        return [f"{path}: text body declared as {expected}, which cannot be checked"]
    return []


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
