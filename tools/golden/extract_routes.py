#!/usr/bin/env python3.11
"""Extract the HTTP route inventory from the last Python version (task card A1).

This script is the *machine* half of A1. It parses the FastAPI sources with
``ast`` (no imports, no network, no database, no side effects) and reports:

* every route decorator (``@app.get`` / ``@router.post`` ...) with its path,
* the decorator -> handler mapping, so handlers that carry two decorators are
  visible (``routers/subtitles.py`` mounts GET+HEAD on two handlers), and
* handler-level detail the hand-written contract needs: path parameters, query
  parameters, whether the body is a raw ``dict`` (JSON) or an upload
  (multipart), which auth helper the handler re-checks, and the response keys it
  literally returns.

Hard requirement from the task card: the totals must be **101 handler functions /
103 decorators**. ``--strict`` turns a mismatch into a non-zero exit, which is
what the acceptance run uses.

The result for 1.1.03 is recorded in ``fixtures/golden/routes/python_routes.json``, which
is what ``validate_routes.py`` compares the contract with. This script itself needs the
Python source, see ``python_source.py``.

Usage::

    python3.11 tools/golden/extract_routes.py
    python3.11 tools/golden/extract_routes.py --strict
    python3.11 tools/golden/extract_routes.py --record --strict
    python3.11 tools/golden/extract_routes.py --json out/routes.json --strict
    python3.11 tools/golden/extract_routes.py --check contracts/routes.yaml --strict

Exit codes: 0 = ok, 1 = totals changed or the contract disagrees with the code,
2 = a source file could not be parsed. No third-party dependencies, so the script
also runs under ``python3.11 -I`` (08-verification.md section 3).
"""

from __future__ import annotations

import argparse
import ast
import hashlib
import json
import sys
from dataclasses import asdict, dataclass, field
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import python_source  # noqa: E402  (same directory)
import yaml_subset  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
RECORDING = REPO_ROOT / "fixtures" / "golden" / "routes" / "python_routes.json"
DEFAULT_CONTRACT = REPO_ROOT / "contracts" / "routes.yaml"

# Baseline commit recorded by ADR-011; the extraction is pinned to it.
BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"

# Acceptance figures from task card A1 / 01-findings.md.
EXPECTED_HANDLERS = 101
EXPECTED_DECORATORS = 103

# ``@app.<method>`` in main.py, ``@router.<method>`` in the routers.
ROUTE_DECORATOR_OBJECTS = {"app", "router"}
ROUTE_METHODS = {"get", "post", "put", "delete", "patch", "head", "options"}

AUTH_HELPERS = {
    "require_media_access",
    "has_app_auth",
    "has_media_access",
    "_require_media_access",
    "_has_app_auth",
    "_has_media_access",
}


@dataclass
class Route:
    """One route decorator together with the handler it decorates."""

    source: str
    lineno: int
    method: str
    python_path: str
    handler: str
    handler_lineno: int
    path_params: list[str] = field(default_factory=list)
    query_params: list[dict] = field(default_factory=list)
    body: str = "none"
    auth_checks: list[str] = field(default_factory=list)
    returns: list[str] = field(default_factory=list)

    @property
    def decorator_ref(self) -> str:
        return f"{self.source}:{self.lineno}"

    @property
    def handler_ref(self) -> str:
        return f"{self.source}:{self.handler_lineno}"


# --------------------------------------------------------------------------- #
# AST extraction
# --------------------------------------------------------------------------- #


def _iter_python_files() -> list[Path]:
    app = python_source.root() / "backend" / "app"
    files = [app / "main.py", *sorted((app / "routers").glob("*.py"))]
    return [path for path in files if path.is_file()]


def _rel(path: Path) -> str:
    return path.resolve().relative_to(python_source.root()).as_posix()


def _is_route_decorator(node: ast.AST) -> bool:
    return (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr.lower() in ROUTE_METHODS
        and isinstance(node.func.value, ast.Name)
        and node.func.value.id in ROUTE_DECORATOR_OBJECTS
        and bool(node.args)
        and isinstance(node.args[0], ast.Constant)
        and isinstance(node.args[0].value, str)
    )


def _path_params(template: str) -> list[str]:
    """Path parameter names in order, with FastAPI converters stripped."""
    names: list[str] = []
    depth = 0
    current = ""
    for char in template:
        if char == "{":
            depth += 1
            current = ""
            continue
        if char == "}":
            depth -= 1
            name = current.split(":")[0].strip()
            if name:
                names.append(name)
            current = ""
            continue
        if depth:
            current += char
    return names


def _annotation_name(node: ast.AST | None) -> str:
    if node is None:
        return ""
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return f"{_annotation_name(node.value)}.{node.attr}"
    if isinstance(node, ast.Constant):
        return str(node.value)
    return ast.unparse(node) if hasattr(ast, "unparse") else ""


def _call_name(node: ast.AST | None) -> str:
    if isinstance(node, ast.Call):
        return _call_name(node.func)
    if isinstance(node, ast.Name):
        return node.id
    if isinstance(node, ast.Attribute):
        return node.attr
    return ""


def _literal(node: ast.AST | None) -> tuple[bool, object]:
    if node is None:
        return False, None
    try:
        return True, ast.literal_eval(node)
    except (ValueError, SyntaxError):
        return False, None


def _extract_params(fn: ast.AST, path_param_names: set[str]) -> tuple[list[dict], str]:
    """Split the declared parameters into query params and a body shape.

    FastAPI rules that matter here:

    * ``name: str = Query("")`` and bare scalars with defaults are query params;
    * ``data: dict`` (no ``Query``/``Path``) is a raw JSON body -> ``json-object``;
    * ``file: UploadFile = File(...)`` makes the whole body
      ``multipart/form-data``; a ``dict`` parameter next to it can never be
      filled (see ``api_movie_change_cover``);
    * ``request: Request`` / ``background_tasks: BackgroundTasks`` are not input.
    """

    query_params: list[dict] = []
    has_upload = False
    has_dict = False
    positional = list(fn.args.args)
    defaults = [None] * (len(positional) - len(fn.args.defaults)) + list(fn.args.defaults)
    pairs = list(zip(positional, defaults))
    pairs.extend(zip(fn.args.kwonlyargs, fn.args.kw_defaults))

    for arg, default in pairs:
        if arg.arg in {"request", "response", "background_tasks"}:
            continue
        if arg.arg in path_param_names:
            # Declared for FastAPI's path matching, not a query parameter.
            continue
        annotation = _annotation_name(arg.annotation)
        if annotation in {"Request", "Response", "BackgroundTasks"}:
            continue
        if "UploadFile" in annotation:
            has_upload = True
            continue
        default_call = _call_name(default)
        if default_call in {"File", "Form"}:
            has_upload = True
            continue
        if annotation == "dict":
            has_dict = True
            continue
        if default_call == "Query":
            schema: dict = {"name": arg.arg, "type": annotation or "any", "required": True, "default": None}
            if isinstance(default, ast.Call):
                for keyword in default.keywords:
                    if keyword.arg == "description":
                        continue
                if default.args:
                    first = default.args[0]
                    if isinstance(first, ast.Constant) and first.value is Ellipsis:
                        schema["required"] = True
                    else:
                        ok, value = _literal(first)
                        schema["required"] = False
                        schema["default"] = value if ok else None
                elif default.keywords:
                    schema["required"] = False
            elif default is not None:
                schema["required"] = False
            query_params.append(schema)
            continue
        if annotation and annotation not in {"int", "str", "float", "bool"}:
            continue
        if not annotation:
            continue
        schema = {"name": arg.arg, "type": annotation, "required": default is None, "default": None}
        if default is not None:
            ok, value = _literal(default)
            schema["default"] = value if ok else None
        query_params.append(schema)

    if has_upload:
        body_kind = "multipart"
    elif has_dict:
        body_kind = "json-object"
    else:
        body_kind = "none"
    return query_params, body_kind


def _called_names(fn: ast.AST) -> list[str]:
    names: list[str] = []
    for node in ast.walk(fn):
        if isinstance(node, ast.Call):
            name = _call_name(node)
            if name and name not in names:
                names.append(name)
    return names


def _declared_response_keys(fn: ast.AST) -> list[str]:
    """Top-level keys of every literal ``return {...}`` plus markers for other returns."""
    keys: list[str] = []
    for node in ast.walk(fn):
        if not isinstance(node, ast.Return) or node.value is None:
            continue
        value = node.value
        if isinstance(value, ast.Dict):
            for key in value.keys:
                if isinstance(key, ast.Constant) and isinstance(key.value, str):
                    if key.value not in keys:
                        keys.append(key.value)
        elif isinstance(value, ast.Call):
            marker = f"call:{_call_name(value)}"
            if marker not in keys:
                keys.append(marker)
        elif isinstance(value, ast.Name):
            marker = f"name:{value.id}"
            if marker not in keys:
                keys.append(marker)
    return keys


def extract() -> tuple[list[Route], dict]:
    """Parse the backend and return (routes, stats)."""

    routes: list[Route] = []
    per_file: dict[str, dict] = {}
    decorators_per_handler: dict[str, int] = {}
    scanned = 0

    for path in _iter_python_files():
        text = path.read_text(encoding="utf-8")
        tree = ast.parse(text, filename=str(path))
        rel = _rel(path)
        file_routes: list[Route] = []
        for node in ast.walk(tree):
            if not isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                continue
            decorators = [item for item in node.decorator_list if _is_route_decorator(item)]
            if not decorators:
                continue
            ident = f"{rel}:{node.lineno}"
            decorators_per_handler[ident] = len(decorators)
            path_names = {name for decorator in decorators for name in _path_params(decorator.args[0].value)}
            query_params, body_kind = _extract_params(node, path_names)
            calls = _called_names(node)
            auth_checks = [name for name in calls if name in AUTH_HELPERS]
            returns = _declared_response_keys(node)
            for decorator in decorators:
                template = decorator.args[0].value
                file_routes.append(
                    Route(
                        source=rel,
                        lineno=decorator.lineno,
                        method=decorator.func.attr.upper(),
                        python_path=template,
                        handler=node.name,
                        handler_lineno=node.lineno,
                        path_params=_path_params(template),
                        query_params=query_params,
                        body=body_kind,
                        auth_checks=auth_checks,
                        returns=returns,
                    )
                )
        routes.extend(file_routes)
        scanned += 1
        if file_routes:
            per_file[rel] = {
                "decorators": len(file_routes),
                "handlers": len({(r.handler, r.handler_lineno) for r in file_routes}),
            }

    routes.sort(key=lambda route: (route.source, route.lineno, route.method))
    multi: list[dict] = []
    seen: dict[tuple[str, int], dict] = {}
    for route in routes:
        ident = (route.source, route.handler_lineno)
        if decorators_per_handler[f"{route.source}:{route.handler_lineno}"] <= 1:
            continue
        entry = seen.setdefault(
            ident,
            {"source": route.source, "handler": route.handler, "line": route.handler_lineno, "methods": []},
        )
        entry["methods"].append(route.method)
    multi = [{**entry, "methods": sorted(entry["methods"])} for entry in seen.values()]

    stats = {
        "baseline_commit": BASELINE_COMMIT,
        "files": per_file,
        "files_scanned": scanned,
        "handler_functions": len(decorators_per_handler),
        "decorators": len(routes),
        "by_method": _count_by(routes, lambda route: route.method),
        "by_file": _count_by(routes, lambda route: route.source),
        "multi_method_handlers": multi,
    }
    return routes, stats


def recorded() -> tuple[list[Route], dict]:
    """What :func:`extract` returned for the last Python version."""
    data = json.loads(RECORDING.read_text(encoding="utf-8"))
    return [Route(**route) for route in data["routes"]], data["stats"]


def _count_by(items: list[Route], key) -> dict[str, int]:
    result: dict[str, int] = {}
    for item in items:
        bucket = key(item)
        result[bucket] = result.get(bucket, 0) + 1
    return dict(sorted(result.items()))


# --------------------------------------------------------------------------- #
# Contract comparison
# --------------------------------------------------------------------------- #


def contract_routes(path: Path) -> list[dict]:
    document = yaml_subset.load_file(path)
    if not isinstance(document, dict) or not isinstance(document.get("routes"), list):
        raise yaml_subset.YamlSubsetError("contract must be a mapping with a 'routes' list")
    return document["routes"]


def check_contract(path: Path, routes: list[Route]) -> list[str]:
    """Compare the hand-written contract with the extracted decorators."""
    problems: list[str] = []
    entries = contract_routes(path)
    code_by_ref = {route.decorator_ref: route for route in routes}

    seen_refs: dict[str, dict] = {}
    for entry in entries:
        ref = entry.get("python_handler")
        if not isinstance(ref, str):
            problems.append(f"{entry.get('id')}: missing python_handler")
            continue
        if ref in seen_refs:
            problems.append(f"{entry.get('id')}: python_handler {ref} already used by {seen_refs[ref].get('id')}")
        seen_refs[ref] = entry
        code = code_by_ref.get(ref)
        if code is None:
            problems.append(f"{entry.get('id')}: python_handler {ref} does not decorate a route")
            continue
        if entry.get("method") != code.method:
            problems.append(
                f"{entry.get('id')}: method {entry.get('method')} but {ref} is {code.method}"
            )
        declared_path = entry.get("path")
        mapping = entry.get("path_mapping") or {}
        if declared_path != code.python_path:
            if mapping.get("python") != code.python_path:
                problems.append(
                    f"{entry.get('id')}: path {declared_path} does not match FastAPI {code.python_path}"
                    " and there is no path_mapping.python for it"
                )

    for ref, code in code_by_ref.items():
        if ref not in seen_refs:
            problems.append(f"missing in routes.yaml: {code.method} {code.python_path} ({ref})")

    for entry in entries:
        for name in ("id", "owner", "auth", "timeout_ms", "stream", "frontend_callers",
                     "request", "responses", "diffs"):
            if name not in entry:
                problems.append(f"{entry.get('id')}: missing field '{name}'")
    return problems


# --------------------------------------------------------------------------- #
# Reporting
# --------------------------------------------------------------------------- #


def print_summary(stats: dict) -> None:
    print(f"baseline commit: {stats['baseline_commit']}")
    print()
    print(f"files scanned: {stats['files_scanned']} (main.py + routers/*.py; files without routes are omitted)")
    print("per file:")
    for source, counts in stats["files"].items():
        print(f"  {source:<40} decorators={counts['decorators']:>3}  handlers={counts['handlers']:>3}")
    print()
    print("by method:")
    for method, count in stats["by_method"].items():
        print(f"  {method:<7} {count:>3}")
    print()
    print(f"total decorators:      {stats['decorators']}")
    print(f"total handler funcs:   {stats['handler_functions']}")
    print()
    print(f"multi-decorator handlers ({len(stats['multi_method_handlers'])}):")
    for entry in stats["multi_method_handlers"]:
        print(f"  {entry['source']}:{entry['line']} {entry['handler']} -> {'+'.join(entry['methods'])}")
    extras = stats["decorators"] - stats["handler_functions"]
    print()
    print("decorators to handlers:")
    print(
        f"  {stats['handler_functions']} = {stats['decorators']} - {extras}"
        f"   ({extras} handler(s) carry an extra HEAD decorator)"
    )


def json_report(routes: list[Route], stats: dict) -> dict:
    return {
        "stats": stats,
        "routes": [
            {
                "method": route.method,
                "python_path": route.python_path,
                "python_handler": route.decorator_ref,
                "handler_function": route.handler,
                "handler_def_line": route.handler_lineno,
                "path_params": route.path_params,
                "query_params": route.query_params,
                "body": route.body,
                "auth_checks_in_handler": route.auth_checks,
                "declared_response_keys": route.returns,
            }
            for route in routes
        ],
    }


def _repo_path(value: str) -> Path:
    """Resolve a CLI path: relative paths are taken from the repository root."""
    candidate = Path(value)
    return candidate if candidate.is_absolute() else (REPO_ROOT / candidate)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--strict", action="store_true",
                        help=f"fail unless the totals are {EXPECTED_HANDLERS} handlers / {EXPECTED_DECORATORS} decorators")
    parser.add_argument("--check", metavar="ROUTES_YAML", type=_repo_path, default=None,
                        help="compare against a routes.yaml contract")
    parser.add_argument("--record", action="store_true", help=f"rewrite {RECORDING.relative_to(REPO_ROOT)}")
    parser.add_argument("--json", metavar="PATH", type=_repo_path, default=None,
                        help="write the full extraction as JSON")
    args = parser.parse_args(argv)

    try:
        routes, stats = extract()
    except SyntaxError as exc:  # pragma: no cover - defensive
        print(f"error: cannot parse backend source: {exc}", file=sys.stderr)
        return 2

    print_summary(stats)
    status = 0

    if args.record:
        RECORDING.parent.mkdir(parents=True, exist_ok=True)
        payload = {"stats": stats, "routes": [asdict(route) for route in routes]}
        RECORDING.write_text(json.dumps(payload, ensure_ascii=False, indent=1) + "\n", encoding="utf-8")

    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        payload = json_report(routes, stats)
        args.json.write_text(json.dumps(payload, ensure_ascii=False, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        print()
        print(f"wrote {args.json}  sha256={hashlib.sha256(args.json.read_bytes()).hexdigest()}")

    if args.strict:
        print()
        if stats["handler_functions"] != EXPECTED_HANDLERS or stats["decorators"] != EXPECTED_DECORATORS:
            print(
                f"STRICT FAIL: expected {EXPECTED_HANDLERS} handlers / {EXPECTED_DECORATORS} decorators, "
                f"got {stats['handler_functions']} / {stats['decorators']}"
            )
            status = 1
        else:
            print(f"STRICT OK: {stats['handler_functions']} handlers / {stats['decorators']} decorators")

    if args.check:
        print()
        print(f"checking contract {args.check.relative_to(REPO_ROOT)} ...")
        if not args.check.is_file():
            print(f"CONTRACT FAIL: {args.check} does not exist")
            return 1
        try:
            problems = check_contract(args.check, routes)
        except yaml_subset.YamlSubsetError as exc:
            print(f"CONTRACT FAIL: cannot parse contract: {exc}")
            return 1
        if problems:
            status = 1
            print(f"CONTRACT FAIL: {len(problems)} problem(s)")
            for problem in problems:
                print(f"  - {problem}")
        else:
            print(
                f"CONTRACT OK: {len(contract_routes(args.check))} contract rows cover all "
                f"{len(routes)} decorators; methods and python_handler line refs match"
            )

    return status


if __name__ == "__main__":
    sys.exit(main())
