#!/usr/bin/env python3.11
"""Generate the TypeScript DTOs in `frontend/sdk/src/generated/` (task card C2).

`07-workstreams.md` C2 asks for "生成 TS 类型到 `frontend/sdk/src/generated/`". The
frontend has to see exactly the shapes the Rust backend will emit, so this reads
the **same** A6 corpus and applies the **same** rules as
`tools/generate_dtos.py`:

| corpus observation | TypeScript |
|---|---|
| present, never null | `T` |
| present, sometimes null | `T \\| null` |
| present or absent, never null | `field?: T` |
| present or absent, sometimes null | `field?: T \\| null` |
| `int` and `float` at one path | `number` (both are `number` in JS) |
| incompatible key sets | a union of interfaces |

Two differences from the Rust side are deliberate and documented in the emitted
header:

* **`int` vs `float` collapses.** JavaScript has one number type, so the
  distinction that matters for byte compatibility (03 §1.2) cannot be expressed
  here. The Rust DTO keeps it; the TS type does not pretend otherwise.
* **`0`/`1` vs `true`/`false` does *not* collapse.** `enabled: number` and
  `locked: boolean` stay exactly as the backend sends them, because a frontend
  that treats `enabled` as a boolean would break on `1`.

Usage
-----
    python3.11 rust/crates/contracts/tools/generate_typescript.py
"""

from __future__ import annotations

import json
import sys
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve()
REPO = HERE.parents[4]
CORPUS = REPO / "fixtures" / "http-corpus"
ROUTES_YAML = REPO / "contracts" / "routes.yaml"
OUT_DIR = REPO / "frontend" / "sdk" / "src" / "generated"

sys.path.insert(0, str(REPO / "tools" / "golden"))
import yaml_subset  # noqa: E402

ENVELOPE_STATUSES = {400, 401, 404, 405, 409, 416, 422, 500, 503}

#: Route id -> exported type name. Mirrors the Rust side's NAME_OVERRIDES so a
#: reviewer can map one to the other; the frontend's existing hand-written types
#: in `frontend/sdk/api/types.ts` use these names too.
NAME_OVERRIDES = {
    "catalog.movies": "MovieListResponse",
    "catalog.favorites": "MovieListResponse",
    "catalog.search": "MovieListResponse",
    "catalog.review_queue.list": "MovieListResponse",
    "user_state.recent_watched": "MovieListResponse",
    "catalog.folder_specials.get": "FolderSpecialsResponse",
    "catalog.folder_specials.save": "FolderSpecialsResponse",
    "catalog.detail": "MovieDetail",
    "subtitles.tracks": "SubtitleTrack",
    "catalog.categories.list": "Category",
    "catalog.library_settings.list": "LibrarySetting",
}

RESERVED = {
    "break", "case", "catch", "class", "const", "continue", "debugger", "default",
    "delete", "do", "else", "enum", "export", "extends", "false", "finally", "for",
    "function", "if", "import", "in", "instanceof", "new", "null", "return",
    "super", "switch", "this", "throw", "true", "try", "typeof", "var", "void",
    "while", "with", "as", "implements", "interface", "let", "package", "private",
    "protected", "public", "static", "yield", "any", "boolean", "constructor",
    "declare", "get", "module", "require", "number", "set", "string", "symbol",
    "type", "from", "of",
}


def pascal(text: str) -> str:
    parts = [c for c in text.replace("-", "_").replace(".", "_").split("_") if c]
    name = "".join(c[:1].upper() + c[1:] for c in parts) or "Item"
    return name if not name[:1].isdigit() else f"N{name}"


def ident(key: str) -> str:
    clean = "".join(ch if ch.isalnum() or ch in "_$" else "_" for ch in key)
    if not clean or clean[:1].isdigit() or clean in RESERVED:
        return f'"{key}"'
    return clean


def scalars_of(value) -> set:
    if isinstance(value, bool):
        return {"bool"}
    if isinstance(value, int):
        return {"int"}
    if isinstance(value, float):
        return {"float"}
    if isinstance(value, str):
        return {"str"}
    return set()


class Observation:
    __slots__ = ("keys", "values")

    def __init__(self, keys, values):
        self.keys = keys
        self.values = values


class Position:
    __slots__ = ("name", "objects", "arrays", "elements", "scalars", "children")

    def __init__(self, name: str):
        self.name = name
        self.objects: list[Observation] = []
        self.arrays = 0
        self.elements: Position | None = None
        self.scalars: set = set()
        self.children: dict[str, Position] = {}

    def record(self, value) -> None:
        if isinstance(value, dict):
            self.objects.append(Observation(tuple(value.keys()), value))
            for key, child in value.items():
                slot = self.children.get(key)
                if slot is None:
                    slot = Position(key)
                    self.children[key] = slot
                slot.record(child)
        elif isinstance(value, list):
            self.arrays += 1
            if value:
                if self.elements is None:
                    self.elements = Position(self.name)
                for child in value:
                    self.elements.record(child)
        else:
            self.scalars |= scalars_of(value)

    @property
    def is_object(self) -> bool:
        return bool(self.objects)

    @property
    def is_array(self) -> bool:
        return self.arrays > 0 and not self.objects


class Group:
    def __init__(self, keys: tuple):
        self.keys = keys
        self.order = keys
        self.present = defaultdict(int)
        self.null = defaultdict(int)
        self.optional_keys: set[str] = set()

    def state(self, key: str) -> str:
        if key in self.optional_keys:
            return "tri_state" if self.null[key] else "optional"
        return "nullable" if self.null[key] else "required"

    def add(self, observation: Observation) -> None:
        for key in observation.keys:
            if observation.values[key] is None:
                self.null[key] += 1
            else:
                self.present[key] += 1


def group_objects(objects):
    by_keyset: dict[frozenset, Group] = {}
    order: list[frozenset] = []
    for observation in objects:
        key = frozenset(observation.keys)
        group = by_keyset.get(key)
        if group is None:
            group = Group(observation.keys)
            by_keyset[key] = group
            order.append(key)
        group.add(observation)
    return [by_keyset[key] for key in order]


def is_subsequence(small: tuple, large: tuple) -> bool:
    iterator = iter(large)
    return all(any(item == candidate for candidate in iterator) for item in small)


def merge_groups(groups):
    merged = list(groups)
    changed = True
    while changed:
        changed = False
        for i in range(len(merged)):
            for j in range(len(merged)):
                if i == j:
                    continue
                small, large = merged[i], merged[j]
                if set(small.keys) >= set(large.keys):
                    continue
                if not is_subsequence(small.order, large.order):
                    continue
                combined = Group(large.order)
                for key in large.order:
                    combined.present[key] = small.present[key] + large.present[key]
                    combined.null[key] = small.null[key] + large.null[key]
                combined.optional_keys = (set(large.keys) - set(small.keys)) | small.optional_keys
                merged[j] = combined
                del merged[i]
                changed = True
                break
            if changed:
                break
    return merged


def looks_like_field_names(keys) -> bool:
    for key in keys:
        if not key:
            return False
        if not (key[0].isalpha() or key[0] == "_"):
            return False
        if not all(ch.isascii() and (ch.isalnum() or ch == "_") for ch in key):
            return False
    return True


def build_globals(records) -> dict[str, Position]:
    globals_: dict[str, Position] = {}

    def slot_for(key: str) -> Position:
        slot = globals_.get(key)
        if slot is None:
            slot = Position(key)
            globals_[key] = slot
        return slot

    def walk(value) -> None:
        if isinstance(value, dict):
            for key, child in value.items():
                slot_for(key).record(child)
                walk(child)
        elif isinstance(value, list):
            for child in value:
                walk(child)

    for record in records:
        body = record["response"].get("body") or {}
        if body.get("encoding") == "utf-8-json" and body.get("text"):
            walk(json.loads(body["text"]))
    return globals_


class Emitter:
    def __init__(self, globals_: dict[str, Position]):
        self.globals = globals_
        self.items: list[str] = []
        self.used: set[str] = set()
        self.wip: list[tuple[frozenset, str]] = []

    def unique(self, wanted: str) -> str:
        if wanted not in self.used:
            self.used.add(wanted)
            return wanted
        index = 2
        while f"{wanted}{index}" in self.used:
            index += 1
        self.used.add(f"{wanted}{index}")
        return f"{wanted}{index}"

    def self_reference(self, position: Position) -> str | None:
        if not position.objects:
            return None
        sets = {frozenset(observation.keys) for observation in position.objects}
        if len(sets) != 1:
            return None
        keys = sets.pop()
        for enclosing, name in reversed(self.wip):
            if keys == enclosing:
                return name
        return None

    def scalar_type(self, position: Position) -> str:
        scalars = set(position.scalars)
        if not scalars:
            fallback = self.globals.get(position.name)
            if fallback is not None:
                scalars = set(fallback.scalars)
        if scalars == {"bool"}:
            return "boolean"
        if scalars <= {"int", "float"} and scalars:
            # JS has one number type; see the module docstring.
            return "number"
        if scalars == {"str"}:
            return "string"
        return "unknown"

    def type_for(self, position: Position, wanted: str, doc: str) -> str:
        if position.is_object:
            return self.object_type(position, wanted, doc)
        if position.is_array:
            element = position.elements
            if element is None:
                fallback = self.globals.get(position.name)
                if fallback is not None:
                    element = fallback.elements
            if element is None:
                return "unknown[]"
            inner = self.type_for(element, f"{wanted}Item", doc)
            return f"({inner})[]" if "|" in inner else f"{inner}[]"
        return self.scalar_type(position)

    def child_type(self, position: Position, key: str, wanted: str, doc: str) -> str:
        child = position.children[key]
        if child.is_object:
            recursion = self.self_reference(child)
            if recursion is not None:
                return recursion
            return self.type_for(child, wanted, doc)
        if child.is_array:
            element = child.elements
            if element is not None and element.is_object:
                recursion = self.self_reference(element)
                if recursion is not None:
                    return f"{recursion}[]"
            return self.type_for(child, wanted, doc)
        if child.scalars:
            return self.scalar_type(child)
        fallback = self.globals.get(key)
        if fallback is None:
            return "unknown"
        return self.type_for(fallback, wanted, doc)

    def object_type(self, position: Position, wanted: str, doc: str) -> str:
        recursion = self.self_reference(position)
        if recursion is not None:
            return recursion
        if not looks_like_field_names(
            {key for observation in position.objects for key in observation.keys}
        ):
            pooled = Position(position.name)
            for observation in position.objects:
                for value in observation.values.values():
                    pooled.record(value)
            inner = self.type_for(pooled, f"{wanted}Value", doc)
            return f"Record<string, {inner}>"
        merged = merge_groups(group_objects(position.objects))
        if len(merged) == 1:
            return self.interface(position, merged[0], self.unique(wanted), doc)
        return self.union(position, merged, self.unique(wanted), doc)

    def fields(self, position: Position, group: Group, name: str) -> list[str]:
        order, seen = [], set()
        for key in group.order:
            if key not in seen:
                seen.add(key)
                order.append(key)
        lines = []
        for key in order:
            state = group.state(key)
            inner = self.child_type(
                position, key, f"{name}{pascal(key)}", ""
            )
            # Three distinct wire states, three distinct TS types:
            #   required            -> `k: T`          always present, never null
            #   optional            -> `k?: T`         may be omitted, never null
            #   nullable            -> `k: T | null`   always present, may be null
            #   tri_state           -> `k?: T | null`  may be omitted *and* may be null
            # Collapsing `optional` into `T | null` would tell consumers a null is
            # possible when the frozen backend never sends one.
            if state == "tri_state":
                ty = f"{inner} | null"
            elif state == "nullable":
                ty = f"{inner} | null"
            else:
                ty = inner
            optional = "?" if state in {"optional", "tri_state"} else ""
            lines.append(f"  {ident(key)}{optional}: {ty};")
        return lines

    def interface(self, position: Position, group: Group, name: str, doc: str) -> str:
        self.wip.append((frozenset(group.keys), name))
        fields = self.fields(position, group, name)
        self.wip.pop()
        text = "\n".join(
            [
                f"/** {doc} */" if doc else "/** Generated from the recorded response. */",
                f"export interface {name} {{",
                *fields,
                "}",
            ]
        )
        self.items.append(text)
        return name

    def union(self, position: Position, groups, name: str, doc: str) -> str:
        variants = []
        for index, group in enumerate(groups):
            variant_name = self.unique(f"{name}Variant{index + 1}")
            self.interface(position, group, variant_name, f"Variant {index + 1} of {name}.")
            variants.append(variant_name)
        text = "\n".join(
            [
                f"/** {doc} */" if doc else "/** Generated from the recorded response. */",
                "/// The frozen handler returns more than one key set for this endpoint.",
                f"export type {name} =",
                *[f"  | {variant}" for variant in variants],
                "  ;",
            ]
        )
        self.items.append(text)
        return name


def emit_envelopes() -> str:
    """The §1.1 error envelope, which every route can return."""
    return """/**
 * One entry of a FastAPI 422 `detail` array (03-contracts.md section 1.1).
 *
 * `input` is whatever the client sent, so it stays `unknown`.
 */
export interface ValidationError {
  type: string;
  loc: string[];
  msg: string;
  input: unknown;
}

/** The three `code` values section 1.1 defines for 503 responses. */
export type ErrorCode =
  | 'module_unavailable'
  | 'storage_unavailable'
  | 'plugin_unavailable';

/**
 * The error response body (03-contracts.md section 1.1).
 *
 * `detail` is a string for a business error and an array for a validation
 * failure, exactly as FastAPI emits it.
 */
export interface ErrorEnvelope {
  detail: string | ValidationError[];
  code?: ErrorCode;
  module?: string;
  plugin?: string;
}

/**
 * Minimal success envelopes the setters share.
 *
 * Every `POST`/`PUT`/`DELETE` that has nothing else to report returns `{ok: true}`.
 */
export interface OkResponse {
  ok: boolean;
}
"""


def main() -> int:
    records = []
    for name in ("normal", "boundary", "error"):
        with (CORPUS / f"{name}.jsonl").open(encoding="utf-8") as handle:
            for line in handle:
                if line.strip():
                    records.append(json.loads(line))
    records.sort(key=lambda record: record["seq"])
    known = {route["id"] for route in yaml_subset.load_file(ROUTES_YAML)["routes"]}

    body_by_route: dict[str, dict[int, list]] = defaultdict(lambda: defaultdict(list))
    for record in records:
        body = record["response"].get("body") or {}
        if body.get("encoding") != "utf-8-json" or not body.get("text"):
            continue
        route_id = record["route_id"]
        if route_id not in known:
            raise AssertionError(f"corpus route `{route_id}` is absent from routes.yaml")
        body_by_route[route_id][record["response"]["status"]].append(
            json.loads(body["text"])
        )

    positions: dict[str, Position] = {}
    for route_id, per_status in body_by_route.items():
        success = [status for status in per_status if status not in ENVELOPE_STATUSES]
        if not success:
            continue
        position = Position(route_id)
        for status in sorted(success):
            for body in per_status[status]:
                position.record(body)
        positions[route_id] = position

    # Pooled positions for routes that share one DTO: re-record every body of the
    # sharing routes into one Position. Merging the already-built Positions would
    # have to recurse into every child; recording the raw bodies again is the
    # faithful way to get the union shape.
    pooled: dict[str, Position] = {}
    by_name: dict[str, list[str]] = defaultdict(list)
    for record in records:
        route_id = record["route_id"]
        override = NAME_OVERRIDES.get(route_id)
        if override is None:
            continue
        body = record["response"].get("body") or {}
        if body.get("encoding") != "utf-8-json" or not body.get("text"):
            continue
        if record["response"]["status"] in ENVELOPE_STATUSES:
            continue
        if route_id not in by_name[override]:
            by_name[override].append(route_id)
        pooled.setdefault(override, Position(override)).record(json.loads(body["text"]))

    emitter = Emitter(build_globals(records))
    aliases: list[str] = []
    covered: set[str] = set()
    for name, route_ids in sorted(by_name.items()):
        position = pooled[name]
        doc = f"Response body of {', '.join(f'`{r}`' for r in route_ids)}."
        if position.is_array:
            element = position.elements
            inner = (
                emitter.type_for(element, f"{name}Item", f"One element of {name}.")
                if element is not None
                else "unknown"
            )
            aliases.append(f"export type {name} = {inner}[];")
        else:
            ty = emitter.type_for(position, name, doc)
            if ty == name:
                continue
            aliases.append(f"export type {name} = {ty};")
        covered.update(route_ids)

    for route_id in sorted(positions):
        if route_id in covered:
            continue
        position = positions[route_id]
        name = f"{pascal(route_id)}Response"
        doc = f"Response body of `{route_id}` (03-contracts.md section 1)."
        if position.is_array:
            element = position.elements
            inner = (
                emitter.type_for(element, f"{name}Item", f"One element of {name}.")
                if element is not None
                else "unknown"
            )
            aliases.append(f"export type {name} = {inner}[];")
        else:
            ty = emitter.type_for(position, name, doc)
            if ty != name:
                aliases.append(f"export type {name} = {ty};")

    OUT_DIR.mkdir(parents=True, exist_ok=True)
    header = [
        "/**",
        " * Generated by `rust/crates/contracts/tools/generate_typescript.py`.",
        " *",
        " * Do not edit these files by hand. They are derived from the A6 HTTP corpus",
        f" * (`fixtures/http-corpus/`, {len(records)} records, baseline commit",
        " * 7975fff6be395f3505728a189ac67b1c86ff1b74), which is also what the Rust DTOs in",
        " * `rust/crates/contracts/src/dto/generated.rs` are generated from.",
        " *",
        " * Two rules from docs/rust-refactor/03-contracts.md section 1.2 are visible here:",
        " *",
        " * - `null`, an absent key and a value are three different things. An optional",
        " *   property is `field?: T` when the backend omits it, and `field?: T | null`",
        " *   when it can also be an explicit `null`.",
        " * - `0`/`1` and `true`/`false` are **not** normalised. `enabled: number` really",
        " *   is an integer and `locked: boolean` really is a boolean; the backend sends",
        " *   both forms and a consumer must not coerce either.",
        " *",
        " * The `int` vs `float` distinction does not survive here because JavaScript has",
        " * one number type. The Rust DTOs keep it (`crate::dto::Number`) because the",
        " * wire bytes depend on it; this file cannot, and does not pretend to.",
        " */",
        "",
    ]
    documents = "\n".join(emitter.items)
    alias_block = "\n".join(sorted(set(aliases)))
    (OUT_DIR / "index.ts").write_text(
        "\n".join(header)
        + "\n"
        + emit_envelopes()
        + "\n"
        + documents
        + "\n\n"
        + alias_block
        + "\n",
        encoding="utf-8",
    )

    (OUT_DIR / "README.md").write_text(
        "\n".join(
            [
                "# `frontend/sdk/src/generated/`",
                "",
                "由任务卡 **C2** 生成，**不要手改**。生成器：",
                "`rust/crates/contracts/tools/generate_typescript.py`。",
                "",
                "## 来源",
                "",
                "`fixtures/http-corpus/`（A6 语料，250 条记录，基线 commit",
                "`7975fff6be395f3505728a189ac67b1c86ff1b74`）。与 Rust 侧",
                "`rust/crates/contracts/src/dto/generated.rs` **同源同规则**。",
                "",
                "## 重新生成",
                "",
                "```bash",
                "python3.11 rust/crates/contracts/tools/generate_typescript.py",
                "```",
                "",
                "生成后必须通过 `tsc`（见 `docs/rust-refactor/lanes/C/C2.md` 的验收命令）。",
                "",
                "## 与 Rust DTO 的三点差异（都是刻意的）",
                "",
                "| 项目 | Rust | TypeScript | 原因 |",
                "|---|---|---|---|",
                "| `int` vs `float` | `crate::dto::Number` 保留 | `number` | JS 只有一个数字类型 |",
                "| `0`/`1` vs `true`/`false` | 各自保留 | 各自保留 | 后端确实两种都发，不得统一 |",
                "| 键顺序 | 契约的一部分 | 不适用 | JS 对象顺序不参与比较 |",
                "",
                "`null` vs 缺省字段在两边都保留：TS 用 `field?: T` / `field?: T | null`",
                "区分，Rust 用 `Option<T>` / `crate::dto::TriState<T>` 区分。",
                "",
            ]
        ),
        encoding="utf-8",
    )

    print(
        f"wrote {OUT_DIR.relative_to(REPO)}/index.ts "
        f"({len(emitter.items)} types, {len(positions)} routes) and README.md"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
