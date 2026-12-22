#!/usr/bin/env python3.11
"""Validate ``contracts/diff-rules.yaml`` (task card A9).

Checks, in order:

1. **Structure** - the sections 08-verification.md section 2 needs are present
   (``pipeline`` / ``policy`` / ``normalization`` / ``comparison`` /
   ``diff_rules`` / ``db_export`` / ``report``), every rule carries the fields
   the harness reads, ids are unique, enums hold.
2. **Registry agreement** - every ``diff`` reference exists in
   ``docs/rust-refactor/09-diff-registry.md``, the declared ``registry_status``
   equals the status in that file, and **no rule uses a not-yet-approved DIFF as
   a waiver**. A pending DIFF may be recorded, but only with
   ``enforcement: refuse-pass`` and ``harness: pending``.
3. **Coverage** - every DIFF entry in the registry is covered exactly once, and
   every DIFF is either backed by a rule or carries a ``verify`` field explaining
   how it is checked outside the harness.
4. **Contract agreement** - route ids referenced by rules exist in
   ``contracts/routes.yaml``; table and column names exist in the golden SQLite
   database (or in ``db/migrations.py`` when the database is absent).
5. **Normalization completeness** - the response header whitelist is exactly the
   9 headers listed in 08-verification.md section 2, the timestamp paths name a
   real table/column, and the alignment keys match section 2 (movies -> path,
   user_data -> (user_id, item_id->path), tags -> (path, tag), others -> primary
   key).
6. **Fail-closed policy** - percentage tolerance is refused anywhere in the
   file, and every waiver rule declares a scope plus a comparison mode.

It also ships the reference reader the Rust harness has to mirror
(``load_rules`` / ``Ruleset.verdict_for``) and a ``--self-test`` that proves the
three verdicts: an approved DIFF waives, a pending DIFF refuses to waive, and an
unregistered difference fails.

No third-party dependencies, so this runs under ``python3.11 -I`` like the rest
of ``tools/golden/`` (see 08-verification.md section 3).

Usage::

    python3.11 tools/golden/validate_diff_rules.py
    python3.11 tools/golden/validate_diff_rules.py --coverage
    python3.11 tools/golden/validate_diff_rules.py --self-test
    python3.11 tools/golden/validate_diff_rules.py --rules contracts/diff-rules.yaml
"""

from __future__ import annotations

import argparse
import json
import re
import sqlite3
import sys
from dataclasses import dataclass, field
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import yaml_subset  # noqa: E402  (same directory)

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_RULES = REPO_ROOT / "contracts" / "diff-rules.yaml"
DEFAULT_REGISTRY = REPO_ROOT / "docs" / "rust-refactor" / "09-diff-registry.md"
DEFAULT_ROUTES = REPO_ROOT / "contracts" / "routes.yaml"
GOLDEN_DB = REPO_ROOT / "fixtures" / "db" / "golden.db"
MIGRATIONS_PY = REPO_ROOT / "backend" / "app" / "db" / "migrations.py"

REQUIRED_SECTIONS = [
    "schema",
    "pipeline",
    "policy",
    "normalization",
    "comparison",
    "primitives",
    "harness_api",
    "diff_rules",
    "db_export",
    "report",
]

REQUIRED_RULE_FIELDS = [
    "id",
    "diff",
    "registry_status",
    "harness",
    "enforcement",
    "scope",
    "reason",
]

HARNESS_STATES = {"applicable", "partial", "not_applicable", "pending"}
ENFORCEMENTS = {"waive", "do-not-waive", "refuse-pass"}

# 08-verification.md section 2: "响应头只比较白名单内的" and lists 9 entries.
SPEC_HEADER_WHITELIST = [
    "Content-Type",
    "Content-Range",
    "Content-Length",
    "Accept-Ranges",
    "Cache-Control",
    "Content-Disposition",
    "X-Content-Duration",
    "X-Transcode-*",
    "Access-Control-*",
]

# 08-verification.md section 2: the alignment keys for the database export.
SPEC_DB_ALIGN = {
    "movies": ["path"],
    "user_data": ["user_id", "item_path"],
    "tags": ["movie_path", "tag"],
}

# The registry states that mean "the difference is allowed".
APPROVED_PREFIX = "已批准"
PENDING_STATUS = "待批准"

# Keys that would smuggle a percentage tolerance back in (section 2 forbids it).
FORBIDDEN_PERCENT_KEYS = re.compile(
    r"(percent|percentage|ratio|similarity|match_pct|pct_threshold)", re.IGNORECASE
)

# Numeric slack keys: illegal inside a rule that grants a waiver ("不接受百分比容错").
FORBIDDEN_SLACK_KEYS = re.compile(
    r"^(tolerance|tolerance_seconds|delta|max_delta|epsilon|slack|threshold|max_abs_delta)$",
    re.IGNORECASE,
)

DIFF_ID_RE = re.compile(r"^DIFF-[0-9]{3}$")


# --------------------------------------------------------------------------- #
# Result plumbing
# --------------------------------------------------------------------------- #
@dataclass
class Report:
    errors: list[str] = field(default_factory=list)
    warnings: list[str] = field(default_factory=list)
    notes: list[str] = field(default_factory=list)

    def error(self, message: str) -> None:
        self.errors.append(message)

    def warn(self, message: str) -> None:
        self.warnings.append(message)

    def note(self, message: str) -> None:
        self.notes.append(message)


# --------------------------------------------------------------------------- #
# Inputs
# --------------------------------------------------------------------------- #
def parse_registry(path: Path) -> dict[str, dict]:
    """Parse the DIFF table in 09-diff-registry.md.

    Returns ``{"DIFF-001": {"title", "comparison", "status"}}``. The template row
    ``DIFF-0xx`` is skipped on purpose (it is documentation, not a registration).
    """
    entries: dict[str, dict] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if not stripped.startswith("| DIFF-"):
            continue
        cells = _split_row(stripped)
        if len(cells) != 9:
            # A row whose cell count is off cannot be trusted: the status column
            # (the last cell) would be read from the wrong index, resolve to
            # "unknown" and silently stop an approved DIFF from waiving. Skip it
            # rather than guess; 09's template row and any nested table land here.
            continue
        diff_id = cells[0]
        if not DIFF_ID_RE.match(diff_id):
            continue
        entries[diff_id] = {
            "title": cells[1],
            "comparison": cells[6],
            "task": cells[7],
            "status": cells[8],
        }
    return entries


def _split_row(row: str) -> list[str]:
    """Split a GFM table row on unescaped pipes.

    ``\\|`` is a legitimate escaped pipe inside a cell (09-diff-registry.md uses
    it for Rust type syntax such as ``string \\| StaffMember[]``). A naive
    ``str.split("|")`` turns that into an extra column and shifts the status
    column, which reads as "unknown" and silently disables the waiver for an
    approved DIFF.
    """
    inner = row.strip()
    if inner.startswith("|"):
        inner = inner[1:]
    if inner.endswith("|") and not inner.endswith("\\|"):
        inner = inner[:-1]
    cells: list[str] = []
    current: list[str] = []
    escaped = False
    for char in inner:
        if escaped:
            current.append("\\" + char if char != "|" else "|")
            escaped = False
            continue
        if char == "\\":
            escaped = True
            continue
        if char == "|":
            cells.append("".join(current).strip())
            current = []
            continue
        current.append(char)
    if escaped:
        current.append("\\")
    cells.append("".join(current).strip())
    return cells


def status_kind(status: str) -> str:
    if status.startswith(APPROVED_PREFIX):
        return "approved"
    if status == PENDING_STATUS:
        return "pending"
    return "unknown"


def parse_routes(path: Path) -> dict[str, dict]:
    document = yaml_subset.load_file(path)
    return {route["id"]: route for route in document["routes"]}


def schema_tables() -> dict[str, list[str]]:
    """Table -> columns, from the golden database, else from migrations.py.

    Opened ``immutable=1`` on purpose: a plain ``mode=ro`` connection creates
    ``golden.db-shm`` / ``golden.db-wal`` next to the committed fixture, which
    dirties the worktree of every agent that runs the validator.
    """
    if GOLDEN_DB.exists():
        connection = sqlite3.connect(f"file:{GOLDEN_DB}?mode=ro&immutable=1", uri=True)
        try:
            names = [
                row[0]
                for row in connection.execute(
                    "SELECT name FROM sqlite_master WHERE type='table' ORDER BY name"
                )
            ]
            return {
                name: [row[1] for row in connection.execute(f'PRAGMA table_info("{name}")')]
                for name in names
            }
        finally:
            connection.close()
    # Fallback: read the CREATE TABLE statements out of the migration module.
    text = MIGRATIONS_PY.read_text(encoding="utf-8")
    tables: dict[str, list[str]] = {}
    for match in re.finditer(r"CREATE TABLE IF NOT EXISTS (\w+) \((.*?)\n\s*\)", text, re.S):
        name = match.group(1)
        body = match.group(2)
        columns = []
        for raw in body.split("\n"):
            line = raw.strip().rstrip(",")
            if not line or line.startswith(("FOREIGN KEY", "PRIMARY KEY", "UNIQUE", "CHECK")):
                continue
            column = line.split()[0].strip('"')
            if column:
                columns.append(column)
        tables[name] = columns
    return tables


# --------------------------------------------------------------------------- #
# Reference reader (the Rust harness must behave like this)
# --------------------------------------------------------------------------- #
@dataclass
class Verdict:
    verdict: str          # pass | waived | fail
    rule: str | None
    diff: str | None
    reason: str


class Ruleset:
    """Minimal reader over ``contracts/diff-rules.yaml``.

    The only API the harness needs:

    * ``rules_by_diff`` - DIFF id -> rule entry
    * ``routes_by_diff`` - DIFF id -> the route ids the rule scopes to
    * ``verdict_for(diff, surface)`` - may this difference be waived?
    """

    def __init__(self, document: dict, registry: dict[str, dict]) -> None:
        self.document = document
        self.registry = registry
        self.rules: list[dict] = document["diff_rules"]
        self.rules_by_diff = {rule["diff"]: rule for rule in self.rules}

    # -- scope helpers ----------------------------------------------------- #
    @staticmethod
    def _scope_routes(rule: dict) -> list[str]:
        scope = rule.get("scope") or {}
        return list(scope.get("routes") or [])

    def routes_by_diff(self) -> dict[str, list[str]]:
        return {
            diff: self._scope_routes(rule)
            for diff, rule in self.rules_by_diff.items()
            if self._scope_routes(rule)
        }

    def rule_for_route(self, route_id: str) -> list[dict]:
        return [rule for rule in self.rules if route_id in self._scope_routes(rule)]

    # -- the decision ------------------------------------------------------ #
    def verdict_for(
        self,
        diff: str | None,
        *,
        route_id: str | None = None,
        difference: bool = True,
    ) -> Verdict:
        """Decide what to do with one observed difference.

        Fail-closed by construction: an unknown DIFF, a pending DIFF, a rule for
        another route, or a rule that does not grant a waiver all produce
        ``fail``. Only ``enforcement: waive`` on an approved DIFF yields
        ``waived``.
        """
        if not difference:
            return Verdict("pass", None, diff, "no difference observed")
        if diff is None:
            return Verdict("fail", None, None, "unregistered difference")

        registered = self.registry.get(diff)
        if registered is None:
            return Verdict("fail", None, diff, f"{diff} is not in 09-diff-registry.md")
        if status_kind(registered["status"]) != "approved":
            return Verdict(
                "fail",
                None,
                diff,
                f"{diff} is {registered['status']}; a pending DIFF never waives",
            )

        rule = self.rules_by_diff.get(diff)
        if rule is None:
            return Verdict("fail", None, diff, f"{diff} has no rule in diff-rules.yaml")
        if rule.get("enforcement") != "waive":
            return Verdict(
                "fail",
                rule["id"],
                diff,
                f"{rule['id']} does not grant a waiver ({rule.get('enforcement')})",
            )
        if rule.get("registry_status") != "approved":
            return Verdict(
                "fail",
                rule["id"],
                diff,
                f"{rule['id']} declares registry_status={rule.get('registry_status')}",
            )
        scoped = self._scope_routes(rule)
        scope_kind = (rule.get("scope") or {}).get("kind")
        if scoped and route_id is not None and route_id not in scoped:
            return Verdict(
                "fail",
                rule["id"],
                diff,
                f"{rule['id']} is scoped to {scoped}, not to {route_id}",
            )
        if not scoped and scope_kind not in {"global", "db", "process", "mixed", "pure-function"}:
            return Verdict(
                "fail",
                rule["id"],
                diff,
                f"{rule['id']} has neither route scope nor a known scope kind",
            )
        return Verdict("waived", rule["id"], diff, rule.get("reason", ""))


def load_rules(rules_path: Path | str = DEFAULT_RULES,
               registry_path: Path | str = DEFAULT_REGISTRY) -> Ruleset:
    document = yaml_subset.load_file(rules_path)
    return Ruleset(document, parse_registry(Path(registry_path)))


# --------------------------------------------------------------------------- #
# Checks
# --------------------------------------------------------------------------- #
def check_structure(document: dict, report: Report) -> None:
    for section in REQUIRED_SECTIONS:
        if section not in document:
            report.error(f"missing section: {section}")
    if document.get("schema") != 1:
        report.error(f"schema must be 1, got {document.get('schema')!r}")

    rules = document.get("diff_rules") or []
    if not rules:
        report.error("diff_rules is empty")
        return

    seen: set[str] = set()
    seen_diff: set[str] = set()
    for index, rule in enumerate(rules):
        where = f"diff_rules[{index}]"
        for field_name in REQUIRED_RULE_FIELDS:
            if field_name not in rule:
                report.error(f"{where}: missing field {field_name}")
        rule_id = rule.get("id")
        if not isinstance(rule_id, str) or not re.match(r"^R-[0-9]{3}$", rule_id):
            report.error(f"{where}: id must look like R-001, got {rule_id!r}")
            continue
        where = rule_id
        if rule_id in seen:
            report.error(f"{rule_id}: duplicate rule id")
        seen.add(rule_id)

        diff = rule.get("diff")
        if diff in seen_diff:
            report.error(f"{rule_id}: {diff} already covered by another rule")
        seen_diff.add(diff)

        if rule.get("harness") not in HARNESS_STATES:
            report.error(f"{where}: harness must be one of {sorted(HARNESS_STATES)}, got {rule.get('harness')!r}")
        if rule.get("enforcement") not in ENFORCEMENTS:
            report.error(f"{where}: enforcement must be one of {sorted(ENFORCEMENTS)}, got {rule.get('enforcement')!r}")

        scope = rule.get("scope")
        if not isinstance(scope, dict) or not scope.get("kind"):
            report.error(f"{where}: scope must be a mapping with a kind")
        elif scope.get("kind") == "route" and not scope.get("routes"):
            report.error(f"{where}: route scope without routes")

        if rule.get("enforcement") == "waive":
            if not isinstance(rule.get("compare"), dict):
                report.error(f"{where}: a waiver rule must declare compare")
            else:
                mode = rule["compare"].get("mode")
                modes = document["primitives"]["modes"]
                if mode not in modes:
                    report.error(f"{where}: unknown compare mode {mode!r}")
                elif modes[mode].get("grants") != "waiver":
                    report.error(
                        f"{where}: enforcement=waive but compare.mode={mode!r} grants "
                        f"{modes[mode].get('grants')!r}; use do-not-waive instead"
                    )
                elif mode in {"right-authoritative", "right-only"} and not (
                    rule["compare"].get("require") or rule["compare"].get("cases")
                ):
                    report.error(f"{where}: {mode} needs require or cases, otherwise it waives everything")
                elif mode in {"subset-by-key", "set-equal", "key-aligned"} and not (
                    rule["compare"].get("collections") or rule["compare"].get("cases")
                ):
                    report.error(
                        f"{where}: {mode} needs collections (the paths and their alignment key), "
                        "otherwise it waives whole documents"
                    )
                elif mode == "conditional" and not (
                    rule["compare"].get("then") and rule["compare"].get("else")
                ):
                    report.error(f"{where}: conditional needs both then and else branches")
        elif rule.get("enforcement") == "do-not-waive":
            compare = rule.get("compare") or {}
            mode = compare.get("mode")
            modes = document["primitives"]["modes"]
            if mode and mode in modes and modes[mode].get("grants") == "waiver":
                report.error(
                    f"{where}: enforcement=do-not-waive but compare.mode={mode!r} grants a "
                    "waiver; pick a non-waiving mode or set enforcement=waive"
                )

    report.note(f"rules: {len(rules)}")


def check_registry_agreement(document: dict, registry: dict[str, dict], report: Report) -> None:
    rules = document.get("diff_rules") or []
    for rule in rules:
        diff = rule.get("diff")
        if diff not in registry:
            report.error(f"{rule['id']}: {diff} does not exist in 09-diff-registry.md")
            continue
        actual = status_kind(registry[diff]["status"])
        declared = rule.get("registry_status")
        if declared != actual:
            report.error(
                f"{rule['id']}: registry_status={declared!r} but 09-diff-registry.md says "
                f"{registry[diff]['status']!r} ({actual})"
            )
        # The hard rule from the task card: no pending DIFF may waive anything.
        if actual != "approved":
            if rule.get("enforcement") != "refuse-pass":
                report.error(
                    f"{rule['id']}: {diff} is {registry[diff]['status']} but enforcement is "
                    f"{rule.get('enforcement')!r}; a not-yet-approved DIFF must use refuse-pass"
                )
            if rule.get("harness") not in {"pending", "not_applicable"}:
                report.error(
                    f"{rule['id']}: {diff} is {registry[diff]['status']} but harness is "
                    f"{rule.get('harness')!r}; it must be 'pending' (or 'not_applicable' when "
                    "the harness never observes it)"
                )
            if rule.get("harness") == "pending" and not rule.get("would_compare"):
                report.error(f"{rule['id']}: a pending DIFF must still declare would_compare")
        else:
            if rule.get("enforcement") == "refuse-pass":
                report.error(
                    f"{rule['id']}: {diff} is approved but enforcement is refuse-pass; "
                    "either grant the waiver or use do-not-waive"
                )
        if rule.get("harness") in {"not_applicable", "partial"} and not rule.get("verify"):
            report.error(f"{rule['id']}: harness={rule['harness']} requires a verify field")


def check_coverage(document: dict, registry: dict[str, dict], report: Report) -> None:
    covered = {rule.get("diff") for rule in document.get("diff_rules") or []}
    missing = sorted(set(registry) - covered)
    extra = sorted(diff for diff in covered if diff not in registry)
    for diff in missing:
        report.error(f"coverage: {diff} ({registry[diff]['title'][:40]}) has no rule")
    for diff in extra:
        report.error(f"coverage: rule references unknown {diff}")
    report.note(f"registry entries: {len(registry)}, covered: {len(covered & set(registry))}")


def check_routes(document: dict, routes: dict[str, dict], report: Report) -> None:
    referenced: dict[str, list[str]] = {}
    for rule in document.get("diff_rules") or []:
        scope = rule.get("scope") or {}
        for route_id in scope.get("routes") or []:
            referenced.setdefault(route_id, []).append(rule["id"])
            if route_id not in routes:
                report.error(f"{rule['id']}: route {route_id} does not exist in contracts/routes.yaml")
        for route_id in scope.get("new_routes") or []:
            # A route introduced by a DIFF (DIFF-003) has no rows in routes.yaml yet.
            if route_id in routes:
                report.warn(f"{rule['id']}: new route {route_id} is already in contracts/routes.yaml")
            else:
                report.warn(
                    f"{rule['id']}: new route {route_id} is documented here but not in "
                    "contracts/routes.yaml yet (A9-G4)"
                )
    report.note(f"route scopes: {len(referenced)} routes referenced")

    # Cross-check in the other direction: a DIFF that routes.yaml attaches to a
    # route should carry a rule that covers that route.
    pending_attached: list[str] = []
    for route in routes.values():
        diffs = route.get("diffs") or []
        for diff in diffs:
            rule = next((r for r in document.get("diff_rules") or [] if r.get("diff") == diff), None)
            if rule is None:
                report.error(f"{route['id']}: routes.yaml references {diff} with no rule")
                continue
            scoped = (rule.get("scope") or {}).get("routes") or []
            if scoped and route["id"] not in scoped:
                report.warn(
                    f"{route['id']}: routes.yaml attaches {diff} but {rule['id']} scopes it to {scoped}"
                )
            if rule.get("registry_status") == "pending":
                pending_attached.append(f"{route['id']}={diff}")
    if pending_attached:
        report.warn(
            "A9-G2: contracts/routes.yaml attaches not-yet-approved DIFFs "
            f"({', '.join(pending_attached)}); those rows must not be read as permission"
        )

    # And the other other direction: an approved rule with route scope whose
    # routes.yaml row does not list the DIFF. Harmless for the harness (this file
    # is authoritative) but it means routes.yaml is stale.
    omitted: list[str] = []
    for rule in document.get("diff_rules") or []:
        if rule.get("registry_status") != "approved":
            continue
        for route_id in (rule.get("scope") or {}).get("routes") or []:
            if route_id in routes and rule["diff"] not in (routes[route_id].get("diffs") or []):
                omitted.append(f"{route_id}={rule['diff']}")
    if omitted:
        report.warn(
            f"A9-G3: {len(omitted)} approved DIFF/route pair(s) missing from contracts/routes.yaml "
            f"diffs ({', '.join(sorted(omitted))}); this file stays authoritative for the harness"
        )


def _known_new_routes(document: dict) -> set[str]:
    """Routes a DIFF introduces before contracts/routes.yaml carries them."""
    new_routes: set[str] = set()
    for rule in document.get("diff_rules") or []:
        for route_id in (rule.get("scope") or {}).get("new_routes") or []:
            new_routes.add(route_id)
    return new_routes


def _check_route_refs(path: str, route_ids, routes: dict[str, dict], new_routes: set[str],
                      report: Report) -> None:
    for route_id in route_ids:
        if route_id in routes:
            continue
        if route_id in new_routes:
            # Reported once, by check_routes (A9-G4); do not repeat it per section.
            report.note(f"{path}: route {route_id} is a new route (see A9-G4)")
            continue
        report.error(f"{path}: route {route_id} does not exist in contracts/routes.yaml")


def check_normalization(document: dict, tables: dict[str, list[str]], report: Report,
                        routes: dict[str, dict] | None = None) -> None:
    normalization = document["normalization"]
    known_new = _known_new_routes(document)
    routes = routes or {}

    if routes:
        for entry in normalization["timestamps"]["http_paths"]:
            _check_route_refs(
                f"timestamps.http_paths[{entry['path']}]",
                entry.get("routes") or [],
                routes,
                known_new,
                report,
            )
        for entry in normalization["timestamps"]["header_paths"]:
            _check_route_refs(
                f"timestamps.header_paths[{entry['header']}]",
                entry.get("routes") or [],
                routes,
                known_new,
                report,
            )
        for entry in normalization["timestamps"]["text_paths"]:
            _check_route_refs(
                f"timestamps.text_paths[{entry['path']}]",
                entry.get("routes") or [],
                routes,
                known_new,
                report,
            )
        for entry in normalization["identifiers"]["paths"]:
            _check_route_refs(
                f"identifiers.paths[{entry['path']}]",
                entry.get("routes") or [],
                routes,
                known_new,
                report,
            )
        for entry in normalization["unordered"]["routes"]:
            _check_route_refs(
                f"unordered.routes[{entry['route']}]",
                [entry["route"]],
                routes,
                known_new,
                report,
            )
        for entry in normalization["nondeterministic_choice"].get("choices") or []:
            _check_route_refs(
                f"nondeterministic_choice[{entry['path']}]",
                entry.get("routes") or [],
                routes,
                known_new,
                report,
            )
        for entry in normalization["response_headers"]["whitelist"]:
            _check_route_refs(
                f"response_headers[{entry['name']}]",
                entry.get("routes") or [],
                routes,
                known_new,
                report,
            )

    headers = normalization["response_headers"]
    whitelist = headers["whitelist"]
    names = [entry["name"] for entry in whitelist]
    if names != SPEC_HEADER_WHITELIST:
        report.error(
            "response header whitelist must be exactly the 9 headers of "
            f"08-verification.md section 2; got {names}"
        )
    if headers.get("count") != len(SPEC_HEADER_WHITELIST):
        report.error(f"response_headers.count must be {len(SPEC_HEADER_WHITELIST)}")
    if headers.get("unmatched") != "ignore":
        report.error("response_headers.unmatched must be 'ignore' (only whitelisted headers compare)")

    timestamps = normalization["timestamps"]
    for column in timestamps["db_columns"]:
        table, name = column["table"], column["column"]
        if table not in tables:
            report.error(f"timestamps.db_columns: unknown table {table}")
        elif name not in tables[table]:
            report.error(f"timestamps.db_columns: unknown column {table}.{name}")
    for column in timestamps["db_not_normalized"]:
        if column["table"] not in tables:
            report.error(f"timestamps.db_not_normalized: unknown table {column['table']}")

    patterns = normalization["identifiers"]["patterns"]
    for name, pattern in patterns.items():
        try:
            re.compile(pattern)
        except re.error as exc:
            report.error(f"identifiers.patterns.{name}: invalid regex ({exc})")
    for entry in normalization["identifiers"]["paths"]:
        pattern_name = entry.get("pattern")
        if pattern_name and pattern_name not in patterns:
            report.error(f"identifiers.paths: unknown pattern {pattern_name!r} for {entry['path']}")

    # ORDER BY RANDOM() endpoints must be compared as sets.
    random_routes = {
        entry["route"]: entry for entry in normalization["unordered"]["routes"]
    }
    for route_id in ("catalog.movies", "catalog.favorites"):
        entry = random_routes.get(route_id)
        if entry is None:
            report.error(f"unordered.routes: missing {route_id} (ORDER BY RANDOM() endpoint)")
            continue
        if entry.get("mode") != "set-equal":
            report.error(f"unordered.routes[{route_id}]: mode must be set-equal")
        if not entry.get("key"):
            report.error(f"unordered.routes[{route_id}]: set comparison needs an alignment key")


def check_db_export(document: dict, tables: dict[str, list[str]], report: Report) -> None:
    export = document["db_export"]
    spec = {entry["table"]: entry for entry in export["tables"]}

    for table, align in SPEC_DB_ALIGN.items():
        entry = spec.get(table)
        if entry is None:
            report.error(f"db_export: missing table {table}")
            continue
        if entry.get("align") != align:
            report.error(
                f"db_export.{table}: align must be {align} per 08-verification.md section 2, "
                f"got {entry.get('align')}"
            )

    user_data = spec.get("user_data") or {}
    align_map = user_data.get("align_map") or {}
    if align_map.get("column") != "item_id" or align_map.get("to") != "item_path":
        report.error("db_export.user_data: item_id must be mapped to movies.path (item_path)")
    tags = spec.get("tags") or {}
    if (tags.get("align_map") or {}).get("column") != "movie_id":
        report.error("db_export.tags: movie_id must be mapped to movies.path (movie_path)")

    for table, entry in spec.items():
        if table not in tables:
            report.error(f"db_export: table {table} does not exist in the schema")
            continue
        for column in entry.get("timestamps") or []:
            if column not in tables[table]:
                report.error(f"db_export.{table}: unknown timestamp column {column}")
        for column in entry.get("exact_columns") or []:
            if column not in tables[table]:
                report.error(f"db_export.{table}: unknown column {column}")
        for column in entry.get("json_text_columns") or []:
            if column not in tables[table]:
                report.error(f"db_export.{table}: unknown json column {column}")
        for column in (entry.get("identifiers") or {}):
            if column not in tables[table]:
                report.error(f"db_export.{table}: unknown identifier column {column}")
        for column in ((entry.get("align_map") or {}).get("column"),):
            if column and column not in tables[table]:
                report.error(f"db_export.{table}: unknown align_map column {column}")
        if not entry.get("align"):
            report.error(f"db_export.{table}: align is empty")

    # Every table in the schema must be either exported or explicitly excluded.
    excluded = set((export.get("excluded_tables") or {}).get("tables") or [])
    for table in tables:
        if table == "sqlite_sequence":
            continue
        if table not in spec and table not in excluded:
            report.warn(f"db_export: table {table} is neither exported nor excluded")


def check_policy(document: dict, report: Report) -> None:
    policy = document["policy"]
    if policy.get("default_verdict") != "fail":
        report.error("policy.default_verdict must be 'fail'")
    if policy.get("percent_tolerance") != "forbidden":
        report.error("policy.percent_tolerance must be 'forbidden' (08-verification.md section 2)")
    if policy.get("unregistered_difference") != "fail":
        report.error("policy.unregistered_difference must be 'fail'")
    pending = policy.get("pending_diffs") or {}
    if pending.get("enforcement") != "refuse-pass":
        report.error("policy.pending_diffs.enforcement must be 'refuse-pass'")

    # No percentage-based knob anywhere in the file. Declarations that *forbid*
    # percentages are fine; anything that grants slack is not.
    def walk(node, path: str) -> None:
        if isinstance(node, dict):
            for key, value in node.items():
                if isinstance(key, str) and FORBIDDEN_PERCENT_KEYS.search(key):
                    if value not in {"forbidden", False, "none", 0}:
                        report.error(
                            f"{path}.{key}: percentage-based tolerances are forbidden "
                            f"(value {value!r})"
                        )
                walk(value, f"{path}.{key}")
        elif isinstance(node, list):
            for index, value in enumerate(node):
                walk(value, f"{path}[{index}]")

    walk(document, "root")

    # Numeric slack (a delta, an epsilon, a threshold) is how a percentage
    # tolerance usually sneaks back in. It is illegal on a waiving rule; on a
    # pending rule it is recorded but flagged, because approving it is a decision
    # for the coordinator, not for this file.
    def slack(node, rule_id: str, waives: bool) -> None:
        if isinstance(node, dict):
            for key, value in node.items():
                if isinstance(key, str) and FORBIDDEN_SLACK_KEYS.match(key):
                    if waives:
                        report.error(
                            f"{rule_id}.{key}: numeric slack is forbidden on a waiving rule "
                            f"(08-verification.md section 2 forbids tolerance); got {value!r}"
                        )
                    elif value:
                        report.warn(f"{rule_id}.{key}: numeric slack {value!r} is only acceptable while the DIFF is pending (see A9-G7)")
                slack(value, rule_id, waives)
        elif isinstance(node, list):
            for value in node:
                slack(value, rule_id, waives)

    for rule in document.get("diff_rules") or []:
        slack(rule, rule.get("id", "<rule>"), rule.get("enforcement") == "waive")

    report_section = document["report"]
    if report_section["gate"].get("unregistered_differences_must_be_zero") is not True:
        report.error("report.gate.unregistered_differences_must_be_zero must be true")
    if report_section["gate"].get("percent_tolerance_report") != "forbidden":
        report.error("report.gate.percent_tolerance_report must be 'forbidden'")
    for stage in ("normalize", "compare", "waive", "report"):
        if stage not in document["pipeline"]["stages"]:
            report.error(f"pipeline.stages is missing {stage}")


def check_verdicts(document: dict, registry: dict[str, dict], routes: dict[str, dict], report: Report) -> None:
    """Exercise the reader: every approved waiver must actually waive."""
    ruleset = Ruleset(document, registry)
    for rule in document["diff_rules"]:
        diff = rule.get("diff")
        if diff not in registry:
            continue  # already reported by check_registry_agreement
        scoped = (rule.get("scope") or {}).get("routes") or []
        route_id = scoped[0] if scoped else None
        if route_id and route_id not in routes:
            route_id = None
        verdict = ruleset.verdict_for(diff, route_id=route_id)
        if rule["enforcement"] == "waive" and status_kind(registry[diff]["status"]) == "approved":
            if verdict.verdict != "waived":
                report.error(f"{rule['id']}: expected 'waived', reader returned {verdict.verdict} ({verdict.reason})")
        elif verdict.verdict != "fail":
            report.error(
                f"{rule['id']}: {diff} is {registry[diff]['status']} with enforcement "
                f"{rule['enforcement']}, but the reader returned {verdict.verdict}"
            )
    report.note(f"reader verdicts: {len(document['diff_rules'])} rules checked")


# --------------------------------------------------------------------------- #
# Negative tests: prove the validator catches the mistakes that matter
# --------------------------------------------------------------------------- #
def negative_test(document: dict, registry: dict[str, dict], routes: dict[str, dict],
                  tables: dict[str, list[str]]) -> int:
    """Mutate an in-memory copy of the rules and assert the validator objects.

    Every mutation is one of the ways this file could rot into "放行没批准的差异"。
    """
    import copy

    try:
        document, registry = _with_pending_sample(document, registry, routes)
    except ValueError as exc:
        print(f"FAIL {exc}")
        return 1
    mutations = [
        (
            f"pending DIFF promoted to a waiver ({_TEST_PENDING_DIFF})",
            lambda doc: _force(doc, _TEST_PENDING_DIFF, {"enforcement": "waive"}),
            f"R-998: {_TEST_PENDING_DIFF} is 待批准 but enforcement is 'waive'",
        ),
        (
            f"pending DIFF promoted to a waiver, harness also changed ({_TEST_PENDING_DIFF})",
            lambda doc: _force(doc, _TEST_PENDING_DIFF, {"enforcement": "waive", "harness": "applicable"}),
            f"R-998: {_TEST_PENDING_DIFF} is 待批准 but harness is 'applicable'",
        ),
        (
            "declared status drifts from the registry (DIFF-019 says pending)",
            lambda doc: _force(doc, "DIFF-019", {"registry_status": "pending"}),
            "registry_status",
        ),
        (
            "waiver without a compare block (DIFF-020)",
            lambda doc: _drop(doc, "DIFF-020", "compare"),
            "must declare compare",
        ),
        (
            "right-authoritative with no requirement (DIFF-048)",
            lambda doc: _force(doc, "DIFF-048", {"compare": {"mode": "right-authoritative"}}),
            "needs require or cases",
        ),
        (
            "unknown compare mode (DIFF-014)",
            lambda doc: _force(doc, "DIFF-014", {"compare": {"mode": "close-enough", "require": {}}}),
            "unknown compare mode",
        ),
        (
            "percentage tolerance reintroduced",
            lambda doc: doc["normalization"].__setitem__("percent_tolerance", 2),
            "percentage-based tolerances are forbidden",
        ),
        (
            "DIFF dropped from coverage",
            lambda doc: doc["diff_rules"].remove(
                next(rule for rule in doc["diff_rules"] if rule["diff"] == "DIFF-045")
            ),
            "has no rule",
        ),
        (
            "rule references a DIFF that is not registered",
            lambda doc: _force(doc, "DIFF-020", {"diff": "DIFF-999"}),
            "does not exist in 09-diff-registry.md",
        ),
        (
            "route scope points at a route that does not exist",
            lambda doc: _force(doc, "DIFF-019", {"scope": {"kind": "route", "routes": ["catalog.nope"]}}),
            "does not exist in contracts/routes.yaml",
        ),
        (
            "db alignment key changed away from path",
            lambda doc: _force_table(doc, "movies", {"align": ["id"]}),
            "align must be",
        ),
        (
            "subset-by-key without a key",
            lambda doc: _force(doc, "DIFF-019", {"compare": {"mode": "subset-by-key"}}),
            "needs collections",
        ),
        (
            "waiving rule switched to a non-waiving mode",
            lambda doc: _force(doc, "DIFF-002", {"compare": {"mode": "identical"}}),
            "grants 'nothing'",
        ),
        (
            "do-not-waive rule switched to a waiving mode",
            lambda doc: _force(doc, "DIFF-015", {"compare": {"mode": "right-authoritative", "require": {}}}),
            "do-not-waive",
        ),
        (
            "numeric slack added to an approved waiver",
            lambda doc: _force(
                doc,
                "DIFF-014",
                {"compare": {"mode": "right-authoritative", "require": {"x": 1}, "max_delta": 2}},
            ),
            "numeric slack is forbidden",
        ),
        (
            "response header whitelist shortened",
            lambda doc: doc["normalization"]["response_headers"]["whitelist"].pop(),
            "exactly the 9 headers",
        ),
        (
            "ORDER BY RANDOM() endpoint compared as an ordered array",
            lambda doc: _force_mode(
                doc, "catalog.movies", {"mode": "ordered-equal"}
            ),
            "mode must be set-equal",
        ),
    ]

    failures = 0
    for label, mutate, expected in mutations:
        mutated = copy.deepcopy(document)
        must_fix = copy.deepcopy(registry)
        try:
            mutate(mutated)
        except Exception as exc:  # pragma: no cover - a broken mutation is a test bug
            print(f"FAIL {label}: could not apply mutation ({exc})")
            failures += 1
            continue
        report = Report()
        check_structure(mutated, report)
        check_registry_agreement(mutated, must_fix, report)
        check_coverage(mutated, must_fix, report)
        check_routes(mutated, routes, report)
        check_normalization(mutated, tables, report, routes)
        check_db_export(mutated, tables, report)
        check_policy(mutated, report)
        check_verdicts(mutated, must_fix, routes, report)
        hit = any(expected in error for error in report.errors)
        failures += 0 if hit else 1
        sample = next((error for error in report.errors if expected in error), "")
        print(f"{'ok  ' if hit else 'FAIL'} {label:62} -> {report.errors.__len__()} error(s)")
        if hit:
            print(f"     {sample}")
        else:
            print(f"     expected an error containing {expected!r}, got {report.errors[:2]}")
    print()
    print(f"negative tests: {len(mutations) - failures}/{len(mutations)} caught")

    # A separate guard, because it is about parsing, not about the mutated
    # document: GFM lets a cell contain an escaped pipe (``\\|``). Splitting on a
    # bare "|" produces an extra column and shifts the status cell, which reads
    # as "unknown" and silently disables the waiver of an approved DIFF.
    escaped_ok = _check_escaped_pipe_row()
    failures += 0 if escaped_ok else 1
    print(
        f"{'ok  ' if escaped_ok else 'FAIL'} {'escaped pipe in a registry row is not a cell break':62}"
        " -> escaped pipe"
    )
    print()
    print(f"negative tests: {len(mutations) + 1 - failures}/{len(mutations) + 1} caught")
    return 0 if failures == 0 else 1


def _check_escaped_pipe_row() -> bool:
    """``_split_row`` must keep ``\\|`` inside one cell and yield exactly 9 cells."""
    row = (
        "| DIFF-999 | t | src | py | SDK 层 `a: string \\| b` | impact | cmp | C1 | 已批准 |"
    )
    cells = _split_row(row)
    return len(cells) == 9 and cells[8] == "已批准" and "string | b" in cells[4]


def _force(document: dict, diff: str, patch: dict) -> None:
    for rule in document["diff_rules"]:
        if rule["diff"] == diff:
            rule.update(patch)
            return
    raise KeyError(diff)


def _drop(document: dict, diff: str, key: str) -> None:
    for rule in document["diff_rules"]:
        if rule["diff"] == diff:
            rule.pop(key, None)
            return
    raise KeyError(diff)


def _force_table(document: dict, table: str, patch: dict) -> None:
    for entry in document["db_export"]["tables"]:
        if entry["table"] == table:
            entry.update(patch)
            return
    raise KeyError(table)


def _force_mode(document: dict, route_id: str, patch: dict) -> None:
    for entry in document["normalization"]["unordered"]["routes"]:
        if entry["route"] == route_id:
            entry.update(patch)
            return
    raise KeyError(route_id)


# --------------------------------------------------------------------------- #
# Coverage table
# --------------------------------------------------------------------------- #
def coverage_table(document: dict, registry: dict[str, dict]) -> list[dict]:
    rows = []
    for rule in document["diff_rules"]:
        diff = rule["diff"]
        rows.append({
            "diff": diff,
            "title": registry[diff]["title"] if diff in registry else "<unknown>",
            "registry_status": registry[diff]["status"] if diff in registry else "<unknown>",
            "rule": rule["id"],
            "harness": rule["harness"],
            "enforcement": rule["enforcement"],
            "surface": _surface_of(rule),
            "handling": _handling_of(rule),
        })
    return rows


def _surface_of(rule: dict) -> str:
    scope = rule.get("scope") or {}
    kind = scope.get("kind")
    if kind == "route":
        return "http: " + ", ".join(scope.get("routes") or [])
    if kind == "db":
        return "db: " + ", ".join(scope.get("tables") or [])
    if kind in {"mixed"}:
        return "db+http: " + ", ".join(scope.get("tables") or [])
    if kind == "pure-function":
        return "pure: " + str(scope.get("crate")) + "." + str(scope.get("function"))
    return str(kind)


def _handling_of(rule: dict) -> str:
    if rule["harness"] == "pending":
        return "pending: 不放行，按 Python 行为比较"
    if rule["harness"] == "not_applicable":
        return "not_applicable: " + str(rule.get("verify", ""))[:60]
    compare = rule.get("compare") or {}
    mode = compare.get("mode", "-")
    if rule["enforcement"] == "do-not-waive":
        return f"{mode}（不授予放行）"
    return mode


def print_coverage(document: dict, registry: dict[str, dict]) -> None:
    rows = coverage_table(document, registry)
    counts = {"applicable": 0, "partial": 0, "not_applicable": 0, "pending": 0}
    waived = 0
    for row in rows:
        counts[row["harness"]] = counts.get(row["harness"], 0) + 1
        if row["enforcement"] == "waive":
            waived += 1
    print(f"DIFF coverage: {len(rows)} entries")
    print(f"  harness=applicable     : {counts['applicable']}")
    print(f"  harness=partial        : {counts['partial']}")
    print(f"  harness=not_applicable : {counts['not_applicable']}")
    print(f"  harness=pending        : {counts['pending']}")
    print(f"  rules granting a waiver: {waived}")
    print()
    # harness x enforcement matrix, so the report can be checked by hand.
    matrix: dict[str, dict[str, int]] = {}
    for row in rows:
        bucket = matrix.setdefault(row["harness"], {})
        bucket[row["enforcement"]] = bucket.get(row["enforcement"], 0) + 1
    enforcements = ["waive", "do-not-waive", "refuse-pass"]
    print(f"{'harness':16}" + "".join(f"{name:15}" for name in enforcements) + "subtotal")
    for harness in ("applicable", "partial", "not_applicable", "pending"):
        bucket = matrix.get(harness, {})
        total = sum(bucket.values())
        print(
            f"{harness:16}"
            + "".join(f"{bucket.get(name, 0):<15}" for name in enforcements)
            + str(total)
        )
    print(
        f"{'subtotal':16}"
        + "".join(f"{sum(1 for row in rows if row['enforcement'] == name):<15}" for name in enforcements)
        + str(len(rows))
    )
    print()
    header = f"{'DIFF':9} {'status':10} {'rule':6} {'harness':15} {'enforcement':13} handling"
    print(header)
    print("-" * len(header))
    for row in rows:
        print(
            f"{row['diff']:9} {row['registry_status']:10} {row['rule']:6} "
            f"{row['harness']:15} {row['enforcement']:13} {row['handling']}"
        )


# --------------------------------------------------------------------------- #
# Self test
# --------------------------------------------------------------------------- #
_TEST_PENDING_DIFF = "DIFF-998"
_TEST_PENDING_ROUTE = "catalog.detail"


def _with_pending_sample(
    document: dict, registry: dict[str, dict], routes: dict[str, dict],
) -> tuple[dict, dict[str, dict]]:
    """Extend only the test inputs, even when the live registry has no pending DIFF."""
    if _TEST_PENDING_DIFF in registry or any(
        rule["diff"] == _TEST_PENDING_DIFF or rule["id"] == "R-998" for rule in document["diff_rules"]
    ):
        raise ValueError("self-test sample DIFF-998 / R-998 collides with the input contract")
    rule = {
        "id": "R-998",
        "diff": _TEST_PENDING_DIFF,
        "registry_status": "pending",
        "harness": "pending",
        "enforcement": "refuse-pass",
        "scope": {"kind": "route", "routes": [_TEST_PENDING_ROUTE]},
        "would_compare": {"mode": "identical"},
        "reason": "Self-test fixture for pending DIFFs",
    }
    for route_id in rule["scope"]["routes"]:
        if route_id not in routes:
            raise ValueError(f"self-test sample R-998 must target existing route {route_id}")
    entry = {"title": "Self-test fixture", "comparison": "identical", "status": PENDING_STATUS}
    return {**document, "diff_rules": [*document["diff_rules"], rule]}, {**registry, _TEST_PENDING_DIFF: entry}


def self_test(document: dict, registry: dict[str, dict], routes: dict[str, dict] | None = None) -> int:
    if routes is None:
        routes = parse_routes(DEFAULT_ROUTES)
    try:
        document, registry = _with_pending_sample(document, registry, routes)
    except ValueError as exc:
        print(f"FAIL {exc}")
        return 1
    ruleset = Ruleset(document, registry)
    if _TEST_PENDING_DIFF not in registry or _TEST_PENDING_DIFF not in ruleset.rules_by_diff:
        print(f"FAIL missing pending sample {_TEST_PENDING_DIFF}")
        return 1
    cases = [
        ("approved DIFF that grants a waiver", "DIFF-001", "playback.stream", "waived"),
        ("approved DIFF with do-not-waive", "DIFF-015", "host.version", "fail"),
        (f"pending DIFF ({_TEST_PENDING_DIFF})", _TEST_PENDING_DIFF, None, "fail"),
        (f"pending DIFF on its own route ({_TEST_PENDING_DIFF})",
         _TEST_PENDING_DIFF, _TEST_PENDING_ROUTE, "fail"),
        ("approved DIFF on a route outside its scope", "DIFF-001", "catalog.movies", "fail"),
        ("no DIFF at all", None, None, "fail"),
        ("DIFF that does not exist", "DIFF-999", None, "fail"),
    ]
    failures = 0
    for label, diff, route_id, expected in cases:
        verdict = ruleset.verdict_for(diff, route_id=route_id)
        ok = verdict.verdict == expected
        if diff == _TEST_PENDING_DIFF:
            ok = ok and verdict.diff == diff and "a pending DIFF never waives" in verdict.reason
        failures += 0 if ok else 1
        print(
            f"{'ok  ' if ok else 'FAIL'} {label:45} diff={str(diff):9} "
            f"expected={expected:7} got={verdict.verdict:7} rule={verdict.rule}"
        )
        if not ok:
            print(f"     reason: {verdict.reason}")
    # A difference with no difference observed is always a pass.
    verdict = ruleset.verdict_for(_TEST_PENDING_DIFF, difference=False)
    ok = verdict.verdict == "pass"
    failures += 0 if ok else 1
    print(f"{'ok  ' if ok else 'FAIL'} {'identical responses':45} expected=pass    got={verdict.verdict}")
    print()
    print(f"self-test: {len(cases) + 1 - failures}/{len(cases) + 1} passed")
    return 0 if failures == 0 else 1


# --------------------------------------------------------------------------- #
# Main
# --------------------------------------------------------------------------- #
def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--rules", default=str(DEFAULT_RULES), help="path to diff-rules.yaml")
    parser.add_argument("--registry", default=str(DEFAULT_REGISTRY), help="path to 09-diff-registry.md")
    parser.add_argument("--routes", default=str(DEFAULT_ROUTES), help="path to routes.yaml")
    parser.add_argument("--coverage", action="store_true", help="print the DIFF coverage table")
    parser.add_argument("--self-test", action="store_true", help="prove the reader waives only approved DIFFs")
    parser.add_argument("--json", action="store_true", help="print the coverage table as JSON")
    parser.add_argument("--quiet", action="store_true", help="only print the verdict line")
    args = parser.parse_args(argv)

    rules_path = Path(args.rules)
    registry_path = Path(args.registry)
    routes_path = Path(args.routes)

    report = Report()
    try:
        document = yaml_subset.load_file(rules_path)
    except (OSError, yaml_subset.YamlSubsetError) as exc:
        print(f"FAIL cannot parse {rules_path}: {exc}")
        return 2
    if not isinstance(document, dict):
        print(f"FAIL {rules_path} does not parse to a mapping")
        return 2

    registry = parse_registry(registry_path)
    if not registry:
        print(f"FAIL no DIFF rows parsed from {registry_path}")
        return 2
    routes = parse_routes(routes_path)
    tables = schema_tables()
    report.note(f"registry: {registry_path.name} ({len(registry)} DIFFs)")
    report.note(f"routes: {routes_path.name} ({len(routes)} routes)")
    report.note(f"schema: {'fixtures/db/golden.db' if GOLDEN_DB.exists() else str(MIGRATIONS_PY.name)} "
                f"({len(tables)} tables)")

    check_structure(document, report)
    check_registry_agreement(document, registry, report)
    check_coverage(document, registry, report)
    check_routes(document, routes, report)
    check_normalization(document, tables, report, routes)
    check_db_export(document, tables, report)
    check_policy(document, report)
    check_verdicts(document, registry, routes, report)

    if args.self_test:
        print("== self-test ==")
        code = self_test(document, registry, routes)
        print()
        if code != 0:
            return code
        print("== negative tests ==")
        code = negative_test(document, registry, routes, tables)
        print()
        if code != 0:
            return code

    if args.coverage or args.json:
        if args.json:
            print(json.dumps(coverage_table(document, registry), ensure_ascii=False, indent=2))
        else:
            print_coverage(document, registry)
        print()

    if not args.quiet:
        for note in report.notes:
            print(f"note: {note}")
        for warning in report.warnings:
            print(f"warn: {warning}")

    if report.errors:
        for error in report.errors:
            print(f"ERROR: {error}")
        print()
        print(f"FAIL {len(report.errors)} error(s), {len(report.warnings)} warning(s)")
        return 1

    print(f"OK {Path(args.rules).relative_to(REPO_ROOT) if Path(args.rules).is_relative_to(REPO_ROOT) else args.rules}: "
          f"{len(document['diff_rules'])} DIFF rules, {len(report.warnings)} warning(s), 0 error(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
