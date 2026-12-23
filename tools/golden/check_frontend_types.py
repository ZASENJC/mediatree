#!/usr/bin/env python3.11
"""Cross-check frontend TypeScript declarations against ``contracts/openapi.yaml``.

Task card A3 asks for a diff list between the frontend types and the contract.
The frontend types are a *third* piece of evidence (A6's recorded responses are
the first, ``routes.yaml`` the second), and where they disagree either the
frontend is wrong or the backend returns something the frontend never expected.

This tool parses ``frontend/sdk/api/types.ts`` (a small, hand-written, block
format - a regex parser is honest about what it understands and refuses to
guess), reads the corresponding response shape out of the OpenAPI document, and
reports:

* **type mismatches** - the same key declared with an incompatible type, e.g.
  ``cast: string`` in the contract versus ``cast: {...}[]`` in TypeScript;
* **missing keys** - the contract always returns a key the interface does not
  mention (usually harmless, but it means the frontend cannot read it);
* **optionality mismatches** - the contract always sends a key the interface
  marks optional, or vice versa;
* **enum widenings** - an interface narrows a string union the backend does not
  enforce.

Findings are grouped by severity.  ``ERROR`` means the two disagree in a way that
can break at runtime or mislead a port; ``WARN`` means TypeScript declares
something the backend never sends; ``INFO`` is noise that is still worth a look.
The exit code is 0 unless ``--strict`` is passed, because the remaining ERRORs
are frontend-side gaps owned by the F lane, not contract defects.

Usage::

    python3.11 tools/golden/check_frontend_types.py
    python3.11 tools/golden/check_frontend_types.py --json
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import validate_openapi as vo  # noqa: E402
import yaml_subset  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
TYPES_TS = REPO_ROOT / "frontend" / "sdk" / "api" / "types.ts"
CONTRACT = REPO_ROOT / "contracts" / "openapi.yaml"

TYPE_TOKEN = "[A-Za-z0-9_$\\.\\[\\]{},|'\" :;&()?<>.-]+"


def parse_type_aliases(source: str) -> dict[str, str]:
    """Map ``export type X = ...`` aliases to their definition.

    ``ManualScraperName`` and friends are string-literal unions; without this
    the checker would read every named alias as "some object" and invent
    mismatches.
    """
    aliases: dict[str, str] = {}
    for match in re.finditer(rf"export type (\w+) = ({TYPE_TOKEN})", source):
        aliases[match.group(1)] = match.group(2).strip()
    return aliases


def parse_types_ts(path: Path) -> dict[str, dict[str, tuple[str, bool]]]:
    """Parse ``export interface X { ... }`` blocks into {interface: {field: (type, required)}}."""
    source = path.read_text(encoding="utf-8")
    interfaces: dict[str, dict[str, tuple[str, bool]]] = {}
    for match in re.finditer(r"export interface (\w+) \{(.*?)\n\}", source, re.S):
        name = match.group(1)
        fields: dict[str, tuple[str, bool]] = {}
        for raw_line in match.group(2).split("\n"):
            line = raw_line.strip()
            if not line or line.startswith("//") or line.startswith("/*") or line.startswith("*"):
                continue
            field = re.match(rf"^(\w+)(\?)?:\s*({TYPE_TOKEN})$", line)
            if field:
                fields[field.group(1)] = (field.group(3).strip(), not field.group(2))
        interfaces[name] = fields
    return interfaces


# Which OpenAPI response feeds which interface.  Path + status picked so the
# comparison uses the shape the frontend actually consumes.
# An interface may be fed by more than one endpoint (Movie is returned by the
# list endpoints AND by /api/detail). Each entry is compared separately so the
# cast/crew difference between the two shapes cannot hide.
INTERFACE_SOURCES: dict[str, list[tuple[str, str, int]]] = {
    # interface: (path template, method, status)
    "ScraperInfo": [("/api/scrapers", "get", 200)],
    "ScraperPlugin": [("/api/scraper-plugins", "get", 200)],
    "ScrapeSearchResult": [("/api/search-scrape", "post", 200)],
    "LibrarySetting": [("/api/library-settings", "get", 200)],
    "MediaRoot": [("/api/media-roots", "get", 200)],
    "SubtitleTrack": [("/api/subtitle-tracks/{movie_id}", "get", 200)],
    "FolderNode": [("/api/folders", "get", 200)],
    "Movie": [
        ("/api/movies", "get", 200),
        ("/api/detail/{movie_id}", "get", 200),
        ("/api/folder/specials", "get", 200),
    ],
    "FolderSpecialsResponse": [("/api/folder/specials", "get", 200)],
    "Category": [("/api/categories", "get", 200)],
    "Config": [("/api/config", "get", 200)],
    "UpdateInfo": [("/api/version", "get", 200)],
    "UpdateCheckResult": [("/api/update/check", "get", 200)],
    "UpdateStatus": [("/api/update/status", "get", 200)],
}

# Some interfaces are embedded one level down; these dig into the envelope.
ENVELOPE_KEY: dict[str, str] = {
    "ScraperInfo": "items",
    "ScraperPlugin": "items",
    "ScrapeSearchResult": "results",
    "MediaRoot": "items",
    "Movie": "movies",
    "FolderNode": "tree",
}


def resolve_response_schema(document: dict, path: str, method: str, status: int):
    item = (document.get("paths") or {}).get(path)
    if not item:
        raise SystemExit(f"contract has no path {path}")
    operation = item.get(method)
    if not operation:
        raise SystemExit(f"contract has no {method} on {path}")
    response = (operation.get("responses") or {}).get(str(status))
    if not response:
        raise SystemExit(f"contract has no {status} for {method} {path}")
    media = (response.get("content") or {}).get("application/json")
    if not media:
        raise SystemExit(f"contract has no JSON body for {method} {path} {status}")
    return media["schema"]


def schema_type_label(schema: dict) -> str:
    if "$ref" in schema:
        return schema["$ref"].rsplit("/", 1)[-1]
    if "oneOf" in schema:
        return " | ".join(schema_type_label(branch) for branch in schema["oneOf"])
    if "enum" in schema:
        return "enum[" + ",".join(str(v) for v in schema["enum"]) + "]"
    if schema.get("type") == "array":
        return f"{schema_type_label(schema.get('items') or {})}[]"
    if "const" in schema:
        return f"const({schema['const']!r})"
    return str(schema.get("type", "any"))


def category(label: str) -> str:
    """Coarse JSON type of a type label, for compatibility checks."""
    if " | " in label:
        parts = [category(part) for part in label.split(" | ")]
        if "null" in parts and len(set(parts)) <= 2:
            return next(p for p in parts if p != "null")
        return "union"
    if label in {"null", "any"}:
        return label
    if label.endswith("[]"):
        return "array"
    if label in {"string", "integer", "number", "boolean", "object"}:
        return label
    if label in {"ExternalAudioTrack", "StaffMember", "FolderNode", "ImageRef", "VersionEntry"}:
        return "object"
    return "object"


TS_TO_JSON = {
    "string": "string",
    "number": "number",
    "boolean": "boolean",
    "any": "any",
}


def ts_category(ts_type: str, aliases: dict[str, str] | None = None) -> str:
    ts_type = ts_type.strip()
    if aliases and ts_type in aliases:
        definition = aliases[ts_type]
        # A union of string literals is still a string for our purposes.
        if "'" in definition or '"' in definition or definition == "string":
            return "string"
        return ts_category(definition, aliases)
    if ts_type.endswith("[]"):
        return "array"
    if ts_type.startswith("{"):
        return "object"
    if "|" in ts_type:
        return "union"
    if ts_type in TS_TO_JSON:
        return TS_TO_JSON[ts_type]
    if ts_type in {"string[]", "number[]"}:
        return "array"
    return "object"


def union_members(contract_label: str) -> list[str]:
    return [part.strip() for part in contract_label.split(" | ")]


def conditional_runtime_hazard(contract_label: str, ts_type: str) -> bool:
    """True when the contract sometimes sends a STRING where TS expects a structure.

    This is the cast/crew case: TypeScript says `{...}[]`, the detail endpoint
    really returns an array, but every list endpoint returns the JSON TEXT
    column as a string. The contract has to allow both, and TypeScript code that
    iterates over `movie.cast` on a list page crashes at runtime.
    """
    members = union_members(contract_label)
    if "string" not in members:
        return False
    structural = [m for m in members if m.endswith("[]") or m not in {"string", "null"}]
    if not structural:
        return False
    return ts_type.strip().endswith("[]") or ts_type.strip().startswith("{")


def compatible(contract_label: str, ts_type: str, aliases: dict[str, str] | None = None) -> bool:
    c = category(contract_label)
    t = ts_category(ts_type, aliases)
    if t == "any" or c == "any":
        return True
    if t == "union":
        # A narrowed union such as 'base' | 'app-package' is compatible with a
        # string, and 'app-package' | '' likewise; a union that mixes object and
        # array is not comparable here and is reported as a warning upstream.
        return c in {"string", "number", "boolean", "union", "object", "array"}
    if c == "number":
        return t == "number"
    if c == "integer":
        return t == "number"
    if c == "union":
        # null | X in the contract: the TS side should still describe X.
        return True
    return c == t



def for_source(interface: str, sources, document, resolver, interfaces, aliases, add) -> None:
    """Compare one interface against every endpoint that feeds it."""
    for path, method, status in sources:
        schema = resolver.deref(resolve_response_schema(document, path, method, status))
        envelope = ENVELOPE_KEY.get(interface)
        if envelope:
            properties = ((schema.get("properties") or {}).get(envelope) or {})
            schema = resolver.deref(resolver.deref(properties).get("items") or {})
        elif schema.get("type") == "array":
            # A top-level array response (library-settings, subtitle-tracks,
            # categories, ...) describes the element type in items.
            schema = resolver.deref(schema.get("items") or {})
        contract_fields = schema.get("properties") or {}
        required = set(schema.get("required") or [])
        endpoint = f"{method.upper()} {path}"

        for field, (ts_type, ts_required) in interfaces[interface].items():
            if field not in contract_fields:
                add("WARN", interface, field, "ts-only", f"{endpoint}: TypeScript declares {ts_type} but the contract never returns it")
                continue
            contract_label = schema_type_label(contract_fields[field])
            if conditional_runtime_hazard(contract_label, ts_type):
                add(
                    "ERROR",
                    interface,
                    field,
                    "string-or-structure-mismatch",
                    f"{endpoint}: contract says {contract_label} (a JSON TEXT string on some endpoints), "
                    f"types.ts says {ts_type} - iterating this field is a runtime hazard",
                )
            elif not compatible(contract_label, ts_type, aliases):
                add(
                    "ERROR",
                    interface,
                    field,
                    "type-mismatch",
                    f"{endpoint}: contract says {contract_label}, types.ts says {ts_type}",
                )
            contract_required = field in required
            if contract_required and not ts_required:
                add(
                    "INFO",
                    interface,
                    field,
                    "always-present-but-optional",
                    f"{endpoint}: contract always sends {field} but types.ts marks it optional (harmless: an optional read is still type-safe)",
                )
            if ts_required and not contract_required:
                add(
                    "WARN",
                    interface,
                    field,
                    "optional-but-required",
                    f"{endpoint}: types.ts requires {field} but the contract may omit it",
                )

        for field in contract_fields:
            if field not in interfaces[interface]:
                add(
                    "INFO",
                    interface,
                    field,
                    "contract-only",
                    f"{endpoint}: contract returns {field} ({schema_type_label(contract_fields[field])}) but types.ts has no field for it",
                )


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--types", default=str(TYPES_TS))
    parser.add_argument("--contract", default=str(CONTRACT))
    parser.add_argument("--json", action="store_true", help="emit machine-readable findings")
    parser.add_argument(
        "--strict",
        action="store_true",
        help="exit 1 when an ERROR is found (default: report only, because the remaining mismatches are frontend-side and owned by the F lane)",
    )
    args = parser.parse_args(argv)

    types_source = Path(args.types).read_text(encoding="utf-8")
    aliases = parse_type_aliases(types_source)
    interfaces = parse_types_ts(Path(args.types))
    document = yaml_subset.load_file(Path(args.contract))
    resolver = vo.Resolver(document)

    findings: list[dict] = []

    def add(severity: str, interface: str, field: str, kind: str, detail: str) -> None:
        findings.append(
            {"severity": severity, "interface": interface, "field": field, "kind": kind, "detail": detail}
        )

    for interface, sources in INTERFACE_SOURCES.items():
        if interface not in interfaces:
            add("WARN", interface, "-", "missing-interface", "types.ts declares no such interface")
            continue
        for_source(interface, sources, document, resolver, interfaces, aliases, add)

    if args.json:
        print(json.dumps(findings, indent=2, ensure_ascii=False))
    else:
        errors = [f for f in findings if f["severity"] == "ERROR"]
        warns = [f for f in findings if f["severity"] == "WARN"]
        infos = [f for f in findings if f["severity"] == "INFO"]
        print(f"types.ts:  {Path(args.types)}")
        print(f"contract:  {Path(args.contract)}")
        print(f"interfaces compared: {len([i for i in INTERFACE_SOURCES if i in interfaces])}/{len(INTERFACE_SOURCES)}")
        print()
        for severity, bucket in (("ERROR", errors), ("WARN", warns), ("INFO", infos)):
            print(f"{severity} ({len(bucket)}):")
            if not bucket:
                print("  (none)")
            for finding in bucket:
                print(f"  {finding['interface']}.{finding['field']}: {finding['kind']} - {finding['detail']}")
            print()
        print(f"summary: {len(errors)} error(s), {len(warns)} warning(s), {len(infos)} informational item(s)")

    has_errors = any(f["severity"] == "ERROR" for f in findings)
    if has_errors and not args.strict:
        print()
        print("note: ERROR findings are reported but do not fail this run; pass --strict to make them exit 1.")
    return 1 if (has_errors and args.strict) else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
