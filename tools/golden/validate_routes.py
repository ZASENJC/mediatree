#!/usr/bin/env python3.11
"""Validate ``contracts/routes.yaml`` (task card A1).

Checks, in order:

1. **Structure** - every route carries the mandatory fields from
   03-contracts.md section 1, ids are unique, enums hold (``auth`` in
   public/app/media/download, ``owner`` in the 02-architecture.md module list,
   upper-case ``method``, real axum path syntax, ``timeout_ms`` >= 0 int,
   ``stream`` bool, ``python_handler`` = existing ``file:line``), responses and
   diffs are well formed.
2. **Code agreement** - a one-to-one match between the 103 decorators the AST
   extractor finds and the 103 contract entries, joined on ``python_handler``
   (the decorator line), so a renamed path cannot silently pass.
3. **Coverage** - 101 handler functions / 103 decorators, and the two GET+HEAD
   handlers appear twice with the same ``python_handler``.
4. **Public allowlist** - the ``auth: public`` set equals what
   ``backend/app/security.py::AuthMiddleware.dispatch`` lets through, evaluated
   per method, in both directions.
5. **Media prefixes** - every ``auth: media`` route starts with one of the 12
   ``MEDIA_ROUTE_PREFIXES`` entries and every entry is covered.
6. **Ownership totals** - per-owner counts and the total must match the
   02-architecture.md section 2 table (authoritative owner answer), which is
   pinned below; a divergence is reported as a conflict, not silently accepted.

Exit code 0 only when every check passes. No third-party dependencies, so the
script also runs under ``python3.11 -I``.

Usage::

    python3.11 tools/golden/validate_routes.py
    python3.11 tools/golden/validate_routes.py --contract contracts/routes.yaml
"""

from __future__ import annotations

import argparse
import ast
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import extract_routes  # noqa: E402  (same directory)
import yaml_subset  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CONTRACT = REPO_ROOT / "contracts" / "routes.yaml"
SECURITY_PY = REPO_ROOT / "backend" / "app" / "security.py"
# F1 (npm workspaces) moved the API client out of src/: it now lives at
# frontend/sdk/api/endpoints.ts. Resolve both locations so the validator keeps
# working across the restructure instead of silently breaking on a path move.
_ENDPOINTS_CANDIDATES = (
    REPO_ROOT / "frontend" / "sdk" / "api" / "endpoints.ts",
    REPO_ROOT / "frontend" / "src" / "api" / "endpoints.ts",
)
ENDPOINTS_TS = next((p for p in _ENDPOINTS_CANDIDATES if p.is_file()), _ENDPOINTS_CANDIDATES[1])

REQUIRED_FIELDS = [
    "id",
    "method",
    "path",
    "owner",
    "auth",
    "timeout_ms",
    "stream",
    "python_handler",
    "frontend_callers",
    "request",
    "responses",
    "diffs",
]

AUTH_LEVELS = {"public", "app", "media", "download"}

# 02-architecture.md section 2 lists route *entries*, counting "GET+HEAD" pairs as
# one line: "6 + 3 + 29 + 3 + 3 + 27 + 9 + 1 + 3 + 9 + 3 + 5 = 101". This contract
# is one row per (method, path) - 103 rows - so the only delta is the two extra
# HEAD rows in `subtitles` (11 instead of 9). Every other owner matches verbatim.
HANDLER_COUNTS_FROM_ARCHITECTURE = {
    "gateway": 6,
    "host": 3,
    "catalog": 29,
    "user-state": 3,
    "scan": 3,
    "metadata": 27,
    "artwork": 9,
    "media-probe": 1,
    "playback": 3,
    "subtitles": 9,
    "backup": 3,
    "updater": 5,
}
# Derived: architecture counts + one extra row per extra HEAD decorator.
EXPECTED_OWNER_COUNTS = {**HANDLER_COUNTS_FROM_ARCHITECTURE, "subtitles": 11}
EXPECTED_ROUTE_ROWS = 103

AXUM_PARAM = re.compile(r"\{(\*?)([A-Za-z_][A-Za-z0-9_]*)\}")
HANDLER_REF = re.compile(r"^[A-Za-z0-9_./-]+\.py:\d+$")

problems: list[str] = []
notes: list[str] = []


def fail(message: str) -> None:
    problems.append(message)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--contract", type=Path, default=DEFAULT_CONTRACT)
    args = parser.parse_args(argv)

    if not args.contract.is_file():
        print(f"error: contract not found: {args.contract}", file=sys.stderr)
        return 2
    try:
        document = yaml_subset.load_file(args.contract)
    except yaml_subset.YamlSubsetError as exc:
        print(f"error: cannot parse {args.contract}: {exc}", file=sys.stderr)
        return 2
    if not isinstance(document, dict) or not isinstance(document.get("routes"), list):
        print("error: contract must be a mapping with a 'routes' list", file=sys.stderr)
        return 2

    routes: list[dict] = document["routes"]
    print(f"contract: {args.contract.relative_to(REPO_ROOT)}")
    print(f"schema:   {document.get('schema')}   contract_version: {document.get('contract_version')}")
    print(f"baseline: {document.get('baseline_commit')}")

    check_duplicate_keys(args.contract)
    check_structure(routes)
    code_routes, stats = extract_routes.extract()
    check_code_agreement(routes, code_routes)
    check_request_shapes(routes, code_routes)
    check_frontend_callers(routes)
    check_static_public_paths(document)
    check_coverage(routes, stats, code_routes)
    public = check_public_allowlist(routes)
    check_media_prefixes(routes)
    check_owner_counts(routes)

    print()
    print(f"routes in contract: {len(routes)}")
    print(f"distinct decorator refs: {len({r.get('python_handler') for r in routes if r.get('python_handler')})}")
    print(f"code decorators:    {stats['decorators']}   code handlers: {stats['handler_functions']}")
    print(f"public routes:      {len(public)}")
    print()
    print("notes:")
    for note in notes:
        print(f"  - {note}")
    print()
    if problems:
        print(f"FAIL: {len(problems)} problem(s)")
        for problem in problems:
            print(f"  - {problem}")
        return 1
    print(
        f"OK: routes.yaml matches the code ({len(code_routes)} decorators / "
        f"{stats['handler_functions']} handlers), the public allowlist, the "
        f"{len(_media_prefixes())} media prefixes and the 02-architecture.md ownership table"
    )
    return 0


# --------------------------------------------------------------------------- #
# 0. duplicate keys
# --------------------------------------------------------------------------- #


def check_duplicate_keys(contract: Path) -> None:
    """同一映射里重复的键会被后一个静默覆盖。

    ``yaml_subset``（以及任何合规 YAML 解析器）按"后者胜"处理重复键，所以
    ``responses: {200: A, 200: B}`` 解析后只剩 ``B``，``A`` 彻底消失。A1 的初版
    契约里有 5 处这样的写法，导致 ``scan.log`` 等路由丢失了正常分支的响应结构，
    而本脚本当时是全绿的（C1 的 xtask 才发现）。这个检查必须放在所有其他检查
    之前：一旦有重复键，后续检查都是在残缺数据上判断。
    """
    lines = contract.read_text(encoding="utf-8").split("\n")
    # 每个缩进层级一个键表。缩进回退时弹出更深（或同级）的层级。
    stack: list[tuple[int, dict[str, int]]] = []
    for index, line in enumerate(lines):
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(line) - len(line.lstrip())
        while stack and stack[-1][0] > indent:
            stack.pop()
        if not stack or stack[-1][0] < indent:
            stack.append((indent, {}))
        # YAML 键可以是数字（HTTP 状态码 200/404 就是最常见的例子）、带引号的
        # 字符串，或裸标量。只按字母开头的正则会把 `200:` 整个跳过——初版正是
        # 因此漏掉了全部 5 处重复的状态码键。
        match = re.match(r"""^(?:"([^"]*)"|'([^']*)'|([^\s:#{}][^:#]*?))\s*:(?:\s|$)""", stripped)
        if not match:
            continue
        key = match.group(1) or match.group(2) or match.group(3)
        key = (key or "").strip()
        # 序列项（`- id: x`）开启一个新的映射，它的键与前一个条目的同名键
        # 不构成重复；把当前层级的键表清空。
        if stripped.startswith("- "):
            stack[-1][1].clear()
        seen = stack[-1][1]
        if key in seen:
            fail(
                f"duplicate key {key!r} at {contract.name}:{index + 1} "
                f"(first appeared at line {seen[key] + 1}); the later value silently "
                f"overwrites the earlier one"
            )
        else:
            seen[key] = index


# --------------------------------------------------------------------------- #
# 1. structure
# --------------------------------------------------------------------------- #


def check_structure(routes: list[dict]) -> None:
    seen_ids: dict[str, int] = {}
    seen_pairs: dict[tuple[str, str], str] = {}
    seen_handlers: dict[str, str] = {}
    for index, route in enumerate(routes):
        label = str(route.get("id") or f"routes[{index}]")
        for name in REQUIRED_FIELDS:
            if name not in route:
                fail(f"{label}: missing required field '{name}'")

        route_id = route.get("id")
        if isinstance(route_id, str):
            if route_id in seen_ids:
                fail(f"{label}: duplicate id (first at routes[{seen_ids[route_id]}])")
            seen_ids[route_id] = index
            if not re.fullmatch(r"[a-z0-9_-]+(\.[a-z0-9_-]+)+", route_id):
                fail(f"{label}: id must be dotted lower_snake, e.g. 'catalog.folders'")

        method = route.get("method")
        if not isinstance(method, str) or method != method.upper():
            fail(f"{label}: method must be upper-case, got {method!r}")
        elif method not in {"GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"}:
            fail(f"{label}: unsupported method {method!r}")

        path = route.get("path")
        if not isinstance(path, str) or not path.startswith("/"):
            fail(f"{label}: path must be absolute, got {path!r}")
        else:
            ok, reason = _validate_axum_path(path)
            if not ok:
                fail(f"{label}: invalid axum path {path!r}: {reason}")
            pair = (str(method), path)
            if pair in seen_pairs:
                fail(f"{label}: duplicate {method} {path} (also {seen_pairs[pair]})")
            seen_pairs[pair] = label

        owner = route.get("owner")
        if owner not in HANDLER_COUNTS_FROM_ARCHITECTURE:
            fail(f"{label}: owner {owner!r} is not a module id from 02-architecture.md section 2")

        auth = route.get("auth")
        if auth not in AUTH_LEVELS:
            fail(f"{label}: auth {auth!r} must be one of {sorted(AUTH_LEVELS)}")

        timeout = route.get("timeout_ms")
        if isinstance(timeout, bool) or not isinstance(timeout, int):
            fail(f"{label}: timeout_ms must be an integer, got {timeout!r}")
        elif timeout < 0:
            fail(f"{label}: timeout_ms must be >= 0 (0 = unlimited)")

        if not isinstance(route.get("stream"), bool):
            fail(f"{label}: stream must be a boolean, got {route.get('stream')!r}")

        handler = route.get("python_handler")
        if not isinstance(handler, str) or not HANDLER_REF.match(handler):
            fail(f"{label}: python_handler must look like 'backend/app/main.py:124', got {handler!r}")
        else:
            source, _, line = handler.rpartition(":")
            source_path = REPO_ROOT / source
            if not source_path.is_file():
                fail(f"{label}: python_handler source does not exist: {source}")
            elif not line.isdigit():
                fail(f"{label}: python_handler line is not numeric: {handler}")
            else:
                total = len(source_path.read_text(encoding="utf-8").splitlines())
                if not 1 <= int(line) <= total:
                    fail(f"{label}: python_handler line {line} is outside {source} (1..{total})")
            if handler in seen_handlers and route.get("method") not in {"HEAD"}:
                fail(
                    f"{label}: python_handler {handler} already used by {seen_handlers[handler]} "
                    "for a non-HEAD route"
                )
            seen_handlers.setdefault(handler, label)

        callers = route.get("frontend_callers")
        if not isinstance(callers, list) or any(not isinstance(item, str) for item in callers):
            fail(f"{label}: frontend_callers must be a list of method names")

        request = route.get("request")
        if not isinstance(request, dict):
            fail(f"{label}: request must be a mapping")
        else:
            for key in request:
                if key not in {"path", "query", "body", "body_fields", "note"}:
                    fail(f"{label}: unexpected request key {key!r}")
            if "body" not in request:
                fail(f"{label}: request.body is required ('none' | 'json-object' | 'multipart')")

        responses = route.get("responses")
        if not isinstance(responses, dict) or not responses:
            fail(f"{label}: responses must be a non-empty mapping of status -> shape")
        else:
            for status in responses:
                if not re.fullmatch(r"[1-5][0-9]{2}", str(status)):
                    fail(f"{label}: responses key {status!r} is not an HTTP status")

        diffs = route.get("diffs")
        if not isinstance(diffs, list) or any(not re.fullmatch(r"DIFF-[0-9]{3}", str(d)) for d in diffs):
            fail(f"{label}: diffs must be a list of DIFF-nnn ids, got {diffs!r}")

        mapping = route.get("path_mapping")
        if mapping is not None:
            if not isinstance(mapping, dict) or not isinstance(mapping.get("python"), str):
                fail(f"{label}: path_mapping must be a mapping with a 'python' path")


def _validate_axum_path(path: str) -> tuple[bool, str]:
    """Reject FastAPI-only syntax and parameter/literal mixing that axum panics on."""
    for converter in (":path", ":int", ":float", ":str", ":uuid"):
        if converter in path:
            return False, f"FastAPI {converter!r} syntax is not axum syntax (use '{{name}}' / '{{*name}}')"
    if "(" in path or ")" in path:
        return False, "axum 0.8 uses '{name}', not '{:name}'"
    if "{" not in path:
        return True, ""
    for match in AXUM_PARAM.finditer(path):
        star = match.group(1)
        if star == "*" and not path.endswith(match.group(0)):
            return False, f"catch-all '{match.group(0)}' must be the last segment"
        start, end = match.span()
        segment_start = path.rfind("/", 0, start) + 1
        segment_end = path.find("/", end)
        segment = path[segment_start: segment_end if segment_end != -1 else len(path)]
        if segment != match.group(0):
            return False, (
                f"parameter {match.group(0)} shares its segment with literal text; axum rejects this with "
                "'Only one parameter is allowed per path segment'"
            )
    if path.count("{") != path.count("}"):
        return False, "unbalanced braces"
    return True, ""


# --------------------------------------------------------------------------- #
# 2. code agreement
# --------------------------------------------------------------------------- #


def check_code_agreement(routes: list[dict], code_routes: list[extract_routes.Route]) -> None:
    code_by_ref = {route.decorator_ref: route for route in code_routes}
    if len(code_by_ref) != len(code_routes):
        fail("extractor produced two code routes for one decorator line")

    contract_refs: dict[str, dict] = {}
    for route in routes:
        ref = route.get("python_handler")
        if isinstance(ref, str):
            if ref in contract_refs:
                fail(f"{route.get('id')}: python_handler {ref} used twice with the same decorator")
            contract_refs[ref] = route

    for ref, code in code_by_ref.items():
        if ref not in contract_refs:
            fail(f"missing in routes.yaml: {code.method} {code.python_path} ({ref})")
            continue
        route = contract_refs[ref]
        if route.get("method") != code.method:
            fail(f"{route.get('id')}: method {route.get('method')} but {ref} is {code.method}")
        python_path = code.python_path
        mapping = route.get("path_mapping") or {}
        if route.get("path") != python_path:
            declared = mapping.get("python")
            if declared != python_path:
                fail(
                    f"{route.get('id')}: path {route.get('path')} differs from the FastAPI path "
                    f"{python_path} without a matching path_mapping.python"
                )
            elif not str(mapping.get("note") or "").strip():
                fail(f"{route.get('id')}: path_mapping needs a note explaining the axum difference")
        elif mapping:
            fail(f"{route.get('id')}: path_mapping given but the paths are identical")

    for ref, route in contract_refs.items():
        if ref not in code_by_ref:
            fail(f"not present in code: python_handler {ref} (id {route.get('id')})")


# --------------------------------------------------------------------------- #
# 2b. request shapes (declared params must match the handler signature)
# --------------------------------------------------------------------------- #


FASTAPI_PARAM = re.compile(r"\{(\*?)([A-Za-z_][A-Za-z0-9_]*)(?::[A-Za-z_][A-Za-z0-9_]*)?\}")


def mapping_param_names(template: str) -> list[str]:
    """Parameter names of either an axum template or a FastAPI template."""
    if any(marker in template for marker in (":path}", ":int}", ":float}", ":str}", ":uuid}")):
        return [match.group(2) for match in FASTAPI_PARAM.finditer(template)]
    return [match.group(2) for match in AXUM_PARAM.finditer(template)]


def check_request_shapes(routes: list[dict], code_routes: list[extract_routes.Route]) -> None:
    """Cross-check ``request`` against the AST-derived handler signature.

    ``source: declared`` query entries must exist in the FastAPI signature with the
    same default; ``source: implicit`` entries are read ad hoc from
    ``request.query_params`` inside the handler; ``source: new`` entries are
    additions from an approved DIFF and must name that DIFF.
    """
    by_ref = {route.decorator_ref: route for route in code_routes}
    declared_count = implicit_count = new_count = 0
    for entry in routes:
        code = by_ref.get(str(entry.get("python_handler")))
        if code is None:
            continue
        label = entry.get("id")
        request = entry.get("request") or {}

        # body kind
        declared_body = request.get("body")
        if declared_body not in {"none", "json-object", "multipart"}:
            fail(f"{label}: request.body {declared_body!r} is not one of none/json-object/multipart")
        elif declared_body != code.body:
            fail(f"{label}: request.body={declared_body} but the handler declares {code.body}")

        # query params
        code_query = {param["name"]: param for param in code.query_params}
        contract_query = request.get("query") or {}
        if not isinstance(contract_query, dict):
            fail(f"{label}: request.query must be a mapping")
            continue
        for name, spec in contract_query.items():
            if not isinstance(spec, dict):
                fail(f"{label}: request.query.{name} must be a mapping with type/required/default/source")
                continue
            source = spec.get("source")
            if source == "declared":
                declared_count += 1
                if name not in code_query:
                    fail(f"{label}: query '{name}' declared in the contract but not in the handler signature")
                    continue
                code_default = code_query[name].get("default")
                contract_default = spec.get("default")
                if code_default != contract_default:
                    fail(
                        f"{label}: query '{name}' default is {contract_default!r} in the contract but "
                        f"{code_default!r} in the handler"
                    )
                if bool(code_query[name].get("required")) != bool(spec.get("required")):
                    fail(f"{label}: query '{name}' required flag differs from the handler signature")
            elif source == "implicit":
                implicit_count += 1
                if name in code_query:
                    fail(f"{label}: query '{name}' marked implicit but it is declared as a FastAPI parameter")
            elif source == "new":
                new_count += 1
                if not entry.get("diffs"):
                    fail(f"{label}: query '{name}' is marked new but the route lists no DIFF")
            else:
                fail(f"{label}: query '{name}' needs source = declared | implicit | new")
        for name in code_query:
            if name not in contract_query:
                fail(f"{label}: handler parameter '{name}' is missing from request.query")

        # path params: must match the axum path in the contract, and the FastAPI
        # path whenever the two are the same (no path_mapping).
        contract_path = request.get("path") or {}
        if not isinstance(contract_path, dict):
            fail(f"{label}: request.path must be a mapping")
            continue
        axum_names = [match.group(2) for match in AXUM_PARAM.finditer(str(entry.get("path") or ""))]
        if sorted(contract_path) != sorted(axum_names):
            fail(
                f"{label}: request.path names {sorted(contract_path)} but the axum path declares "
                f"{sorted(axum_names)}"
            )
        if not entry.get("path_mapping") and sorted(contract_path) != sorted(code.path_params):
            fail(
                f"{label}: request.path names {sorted(contract_path)} but the FastAPI path has "
                f"{sorted(code.path_params)}"
            )
        if entry.get("path_mapping") and sorted(code.path_params) != sorted(
            mapping_param_names(str((entry.get("path_mapping") or {}).get("python") or ""))
        ):
            fail(f"{label}: path_mapping.python does not declare the same parameters as python_handler")
    notes.append(
        f"request shapes: {declared_count} declared query params, {implicit_count} implicit, {new_count} new (DIFF)"
    )


# --------------------------------------------------------------------------- #
# 2c. frontend callers exist
# --------------------------------------------------------------------------- #


def _endpoint_methods() -> set[str]:
    """Method names defined on the ``api`` object in frontend/src/api/endpoints.ts."""
    text = ENDPOINTS_TS.read_text(encoding="utf-8")
    start = text.find("export const api = {")
    if start == -1:
        raise RuntimeError("'export const api = {' not found in endpoints.ts")
    body = text[start:]
    # Both ``key: value`` and ES6 shorthand ``key,`` (e.g. ``ensureMediaToken,``).
    named = set(re.findall(r"^  ([A-Za-z_][A-Za-z0-9_]*):", body, re.MULTILINE))
    shorthand = set(re.findall(r"^  ([A-Za-z_][A-Za-z0-9_]*),$", body, re.MULTILINE))
    return named | shorthand


def check_frontend_callers(routes: list[dict]) -> None:
    """Every listed caller must be a real ``api.*`` method (full mapping is A2's job)."""
    known = _endpoint_methods()
    referenced: set[str] = set()
    for entry in routes:
        for caller in entry.get("frontend_callers") or []:
            referenced.add(caller)
            if caller not in known:
                fail(f"{entry.get('id')}: frontend_callers entry {caller!r} is not a method in endpoints.ts")
    # Members that are not HTTP calls (local helpers), so they legitimately map to no route.
    local_only = {"logout", "resolveUrl", "resolveMediaUrl"}
    unused = sorted(known - referenced - local_only)
    if unused:
        fail(f"endpoints.ts methods with no route in routes.yaml: {', '.join(unused)}")
    notes.append(
        f"frontend: {len(referenced)}/{len(known - local_only)} endpoints.ts request methods mapped "
        f"to a route; {len(local_only)} local-only members skipped"
    )


# --------------------------------------------------------------------------- #
# 3. coverage
# --------------------------------------------------------------------------- #


def check_coverage(routes: list[dict], stats: dict, code_routes: list[extract_routes.Route]) -> None:
    if stats["handler_functions"] != extract_routes.EXPECTED_HANDLERS:
        fail(f"handler count is {stats['handler_functions']}, expected {extract_routes.EXPECTED_HANDLERS}")
    if stats["decorators"] != extract_routes.EXPECTED_DECORATORS:
        fail(f"decorator count is {stats['decorators']}, expected {extract_routes.EXPECTED_DECORATORS}")

    multi = stats["multi_method_handlers"]
    if len(multi) != 2:
        fail(f"expected exactly 2 GET+HEAD handlers, found {len(multi)}")
    for entry in multi:
        ref = f"{entry['source']}:{entry['line']}"
        if sorted(entry["methods"]) != ["GET", "HEAD"]:
            fail(f"{ref} ({entry['handler']}) carries {entry['methods']}, expected GET+HEAD")
        declared = [r for r in routes if str(r.get("python_handler", "")).startswith(ref.rsplit(":", 1)[0] + ":")]
        matching = [r for r in declared if r.get("python_handler") in {
            c.decorator_ref for c in code_routes if c.handler == entry["handler"]}]
        if sorted(r.get("method") for r in matching) != ["GET", "HEAD"]:
            fail(f"{ref}: contract rows for {entry['handler']} are {[r.get('method') for r in matching]}")
    notes.append(
        "GET+HEAD handlers: "
        + ", ".join(f"{e['source']}:{e['line']} {e['handler']}" for e in multi)
    )

    # 103 rows must land on 101 distinct handler functions: the two GET+HEAD
    # handlers contribute two rows each, every other handler contributes one.
    by_ref = {route.decorator_ref: route for route in code_routes}
    distinct_functions = {
        (code.source, code.handler_lineno)
        for code in (by_ref.get(str(entry.get("python_handler"))) for entry in routes)
        if code is not None
    }
    if len(distinct_functions) != extract_routes.EXPECTED_HANDLERS:
        fail(
            f"contract maps onto {len(distinct_functions)} distinct handler functions, expected "
            f"{extract_routes.EXPECTED_HANDLERS}"
        )
    notes.append(f"distinct handler functions covered: {len(distinct_functions)}")


# --------------------------------------------------------------------------- #
# 4. public allowlist
# --------------------------------------------------------------------------- #


def _dispatch_source() -> str:
    text = SECURITY_PY.read_text(encoding="utf-8")
    tree = ast.parse(text)
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and node.name == "AuthMiddleware":
            for body in node.body:
                if isinstance(body, ast.AsyncFunctionDef) and body.name == "dispatch":
                    lines = text.splitlines()
                    return "\n".join(lines[body.lineno - 1: body.end_lineno])
    raise RuntimeError("AuthMiddleware.dispatch not found in security.py")


def _python_public(method: str, path: str) -> bool:
    """Re-implementation of AuthMiddleware.dispatch: does it pass the allowlist?"""
    if path.startswith("/assets"):
        return True
    if path in {"/login-logo.png", "/site-logo.png"}:
        return True
    if path in {
        "/api/auth/login",
        "/api/auth/setup",
        "/api/auth/status",
        "/api/health",
        "/api/version",
    }:
        return True
    if path.startswith("/api/cached-cover/"):
        return True
    if path.startswith("/fonts/"):
        return True
    if method in {"GET", "HEAD"} and path == "/api/subtitle-fonts":
        return True
    if method in {"GET", "HEAD"} and path.startswith("/api/subtitle-fonts/"):
        return True
    return False


def _concrete_path(template: str) -> str:
    def replace(match: re.Match) -> str:
        name = match.group(2)
        return str(1) if name in {"movie_id", "index", "cat_id", "tmdb_id", "person_id", "series_id",
                                  "season_num", "ep_num", "track_index"} else "probe-value"

    return AXUM_PARAM.sub(replace, template)


def check_public_allowlist(routes: list[dict]) -> list[dict]:
    public_routes = [route for route in routes if route.get("auth") == "public"]
    declared: set[str] = set()
    for route in public_routes:
        method = str(route.get("method"))
        path = str(route.get("path"))
        declared.add(f"{method} {path}")
        if not _python_public(method, _concrete_path(path)):
            fail(f"{route.get('id')}: auth=public but {method} {path} is NOT bypassed by security.py")

    # Every bypassed API path must be declared public, and nothing else may be.
    expected = {
        "POST /api/auth/login",
        "POST /api/auth/setup",
        "GET /api/auth/status",
        "GET /api/health",
        "GET /api/version",
        "GET /api/cached-cover/{cache_key}",
        "GET /api/subtitle-fonts",
        "GET /api/subtitle-fonts/default",
        "HEAD /api/subtitle-fonts/default",
        "GET /api/subtitle-fonts/{*name}",
        "HEAD /api/subtitle-fonts/{*name}",
    }
    for missing in sorted(expected - declared):
        fail(f"security.py bypasses {missing} but routes.yaml does not mark it public")
    for extra in sorted(declared - expected):
        fail(f"routes.yaml marks {extra} public but the allowlist does not cover it")

    dispatch = _dispatch_source()
    for needle in ('"/api/auth/login"', '"/api/health"', '"/api/version"', '"/api/cached-cover/"',
                   '"/api/subtitle-fonts"', '"/fonts/"', '"/assets"'):
        if needle not in dispatch:
            fail(f"security.py dispatch() no longer contains {needle}; re-verify the public paraphrase")

    notes.append(f"public: {', '.join(sorted(declared))}")
    return public_routes


# --------------------------------------------------------------------------- #
# 4b. static public paths (the non-handler half of the allowlist)
# --------------------------------------------------------------------------- #


def check_static_public_paths(document: dict) -> None:
    entries = document.get("static_public_paths")
    if not isinstance(entries, list) or not entries:
        fail("static_public_paths must list /assets, /fonts, /login-logo.png and /site-logo.png")
        return
    declared = {}
    for entry in entries:
        if not isinstance(entry, dict) or "path" not in entry or "match" not in entry:
            fail(f"static_public_paths entry is malformed: {entry!r}")
            continue
        if entry["match"] not in {"exact", "prefix"}:
            fail(f"static_public_paths {entry['path']}: match must be 'exact' or 'prefix'")
        declared[str(entry["path"])] = str(entry["match"])
        if not str(entry.get("served_by") or "").strip():
            fail(f"static_public_paths {entry['path']}: served_by must cite main.py")
    expected = {"/assets": "prefix", "/fonts": "prefix",
                "/login-logo.png": "exact", "/site-logo.png": "exact"}
    if declared != expected:
        fail(f"static_public_paths is {declared}, expected {expected}")
    notes.append(
        "static public paths: " + ", ".join(f"{path} ({match})" for path, match in sorted(declared.items()))
    )


# --------------------------------------------------------------------------- #
# 5. media prefixes
# --------------------------------------------------------------------------- #


def _media_prefixes() -> tuple[str, ...]:
    text = SECURITY_PY.read_text(encoding="utf-8")
    for node in ast.parse(text).body:
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == "MEDIA_ROUTE_PREFIXES":
                    return tuple(element.value for element in node.value.elts)
    raise RuntimeError("MEDIA_ROUTE_PREFIXES not found in security.py")


def check_media_prefixes(routes: list[dict]) -> None:
    prefixes = _media_prefixes()
    if len(prefixes) != 12:
        fail(f"MEDIA_ROUTE_PREFIXES has {len(prefixes)} entries, expected 12")
    covered: set[str] = set()
    for route in routes:
        if route.get("auth") != "media":
            continue
        concrete = _concrete_path(str(route.get("path")))
        matches = [p for p in prefixes if concrete.startswith(p)]
        if not matches:
            fail(f"{route.get('id')}: auth=media but {route.get('path')} matches no MEDIA_ROUTE_PREFIXES entry")
            continue
        covered.add(matches[0])
    for prefix in prefixes:
        if prefix not in covered:
            fail(f"MEDIA_ROUTE_PREFIXES entry {prefix!r} is not covered by any auth=media route")

    notes.append(f"media prefixes covered: {len(covered)}/{len(prefixes)}")


# --------------------------------------------------------------------------- #
# 6. ownership totals
# --------------------------------------------------------------------------- #


def check_owner_counts(routes: list[dict]) -> None:
    counts: dict[str, int] = {}
    for route in routes:
        owner = str(route.get("owner"))
        counts[owner] = counts.get(owner, 0) + 1
    for owner, expected in EXPECTED_OWNER_COUNTS.items():
        actual = counts.get(owner, 0)
        if actual != expected:
            fail(
                f"owner {owner!r}: {actual} routes in routes.yaml, expected {expected} "
                f"(02-architecture.md: {HANDLER_COUNTS_FROM_ARCHITECTURE[owner]} entries"
                f"{' + 2 HEAD rows' if owner == 'subtitles' else ''})"
            )
    for owner in counts:
        if owner not in EXPECTED_OWNER_COUNTS:
            fail(f"owner {owner!r} is not in the 02-architecture.md table")
    if len(routes) != EXPECTED_ROUTE_ROWS:
        fail(f"route rows: {len(routes)}, expected {EXPECTED_ROUTE_ROWS}")

    # 02-architecture.md counts *handler functions*, so collapse the GET+HEAD rows
    # back onto one handler before comparing with the 101 formula.
    by_ref = {route.decorator_ref: route for route in extract_routes.extract()[0]}
    handler_owner: dict[tuple[str, int], str] = {}
    for entry in routes:
        code = by_ref.get(str(entry.get("python_handler")))
        if code is None:
            continue
        handler_owner[(code.source, code.handler_lineno)] = str(entry.get("owner"))
    handler_counts: dict[str, int] = {}
    for owner in handler_owner.values():
        handler_counts[owner] = handler_counts.get(owner, 0) + 1
    for owner, expected in HANDLER_COUNTS_FROM_ARCHITECTURE.items():
        actual = handler_counts.get(owner, 0)
        if actual != expected:
            fail(
                f"owner {owner!r}: {actual} handler functions, but 02-architecture.md section 2 "
                f"says {expected}"
            )
    if len(handler_owner) != EXPECTED_ROUTE_ROWS - 2:
        fail(f"owner mapping covers {len(handler_owner)} handler functions, expected 101")

    notes.append(
        "owner rows: " + " ".join(f"{o}={counts.get(o, 0)}" for o in EXPECTED_OWNER_COUNTS)
    )
    notes.append(
        "owner handler functions: "
        + " ".join(f"{o}={handler_counts.get(o, 0)}" for o in HANDLER_COUNTS_FROM_ARCHITECTURE)
        + f"  (sum {sum(handler_counts.values())})"
    )


if __name__ == "__main__":
    sys.exit(main())
