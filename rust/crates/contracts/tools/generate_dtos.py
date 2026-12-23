#!/usr/bin/env python3.11
"""Generate `src/dto/generated.rs` from the A6 HTTP corpus (task card C2).

Why generated instead of hand-written
-------------------------------------
`docs/rust-refactor/07-workstreams.md` C2 asks for DTOs covering all 103 route
rows and holds them to one acceptance test: every recorded response must survive
`deserialize -> serialize` **byte for byte** (`03-contracts.md` §1.2). Two
properties make that a codegen problem rather than a typing problem:

* **Key order is part of the contract.** serde emits struct fields in declaration
  order, so the field order here *is* the contract. Hand-copying ~60 structs and
  ~700 fields from the corpus would drift on the first edit.
* **The corpus is the only authority.** `contracts/openapi.yaml` (A3) does not
  exist at this baseline, so the recorded bodies are simultaneously the shape
  inventory and the golden data.

The generated file is checked in. `tests/corpus_roundtrip.rs` proves byte
equality for all 250 records and fails loudly if the corpus or this generator
drifts from the checked-in code.

Type mapping (03-contracts.md §1.2 — "不得统一修正")
---------------------------------------------------
| observed in corpus                | Rust                                        |
|-----------------------------------|---------------------------------------------|
| present, never null               | `T`                                         |
| present, sometimes null           | `Option<T>` (no `skip_serializing_if`)      |
| present or absent, never null     | `Option<T>` + `skip_serializing_if`         |
| present or absent, sometimes null | `Option<Option<T>>` + `skip_serializing_if` |
| `int` and `float` at one path     | [`crate::dto::Number`]                      |
| incompatible key sets             | `#[serde(untagged)]` enum, one variant each |

Every generated struct carries `deny_unknown_fields`. That is what keeps the
untagged enums unambiguous (serde picks the first variant that accepts the input,
and a narrower variant would otherwise silently swallow extra keys) and it turns
contract drift into a loud parse error instead of a dropped field.

Usage
-----
    python3.11 rust/crates/contracts/tools/generate_dtos.py
"""

from __future__ import annotations

import json
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

REPO = Path(__file__).resolve().parents[4]
CORPUS = REPO / "fixtures" / "http-corpus"
ROUTES_YAML = REPO / "contracts" / "routes.yaml"
OUT = Path(__file__).resolve().parents[1] / "src" / "dto" / "generated.rs"

sys.path.insert(0, str(REPO / "tools" / "golden"))
import yaml_subset  # noqa: E402

#: Statuses that carry an error envelope (03-contracts.md §1.1) rather than a
#: route-specific success body.
ENVELOPE_STATUSES = {400, 401, 404, 405, 409, 416, 422, 500, 503}

#: Route-level type names, so the generated identifiers read like the domain
#: instead of like `CatalogMoviesResponse`.
NAME_OVERRIDES = {
    # The five list endpoints return the same Movie DTO.
    "catalog.movies": "MovieListResponse",
    "catalog.favorites": "MovieListResponse",
    "catalog.search": "MovieListResponse",
    "catalog.review_queue.list": "MovieListResponse",
    "user_state.recent_watched": "MovieListResponse",
    # Setter endpoints that return the refreshed specials payload.
    "catalog.folder_specials.get": "FolderSpecialsResponse",
    "catalog.folder_specials.save": "FolderSpecialsResponse",
    # Domain names for the two "single object" responses the frontend types by
    # name (frontend/sdk/api/endpoints.ts).
    "catalog.detail": "MovieDetail",
    "subtitles.tracks": "SubtitleTrack",
    "catalog.categories.list": "Category",
    "catalog.library_settings.list": "LibrarySetting",
}

RUST_KEYWORDS = {
    "as", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod",
    "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct",
    "super", "trait", "true", "type", "unsafe", "use", "where", "while", "async",
    "await", "box", "do", "final", "macro", "override", "priv", "try", "typeof",
    "unsized", "virtual", "yield", "abstract", "become",
}


# --------------------------------------------------------------------------- #
# Small helpers
# --------------------------------------------------------------------------- #
def pascal(text: str) -> str:
    parts = [c for c in text.replace("-", "_").replace(".", "_").split("_") if c]
    return "".join(c[:1].upper() + c[1:] for c in parts) or "Item"


def field_ident(key: str) -> str:
    """A Rust field identifier for a JSON key, or a `r#`-escaped keyword."""
    clean = "".join(ch if ch.isalnum() or ch == "_" else "_" for ch in key)
    while "__" in clean:
        clean = clean.replace("__", "_")
    clean = clean.strip("_") or "value"
    if clean[:1].isdigit() or clean in RUST_KEYWORDS:
        return f"r#{clean}"
    return clean


def type_ident(text: str) -> str:
    """A Rust *type* name. Unlike a field name it must be a plain identifier, so a
    `/` inside a type name (`ScanStatusResponse…Fixture/upstream`, which comes from
    a key that is a filesystem path) is sanitised instead of escaped."""
    cleaned = "".join(ch if ch.isalnum() else "_" for ch in text)
    while "__" in cleaned:
        cleaned = cleaned.replace("__", "_")
    cleaned = cleaned.strip("_")
    if not cleaned:
        return "Item"
    if cleaned[:1].isdigit():
        cleaned = f"N{cleaned}"
    return cleaned


def rust_string(value: str) -> str:
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )
    return f'"{escaped}"'


def keyset_of(position: Position) -> frozenset | None:
    """The single key set of an object position, or `None` when it is not one."""
    if not position.objects:
        return None
    sets = {frozenset(observation.keys) for observation in position.objects}
    if len(sets) != 1:
        return None
    return sets.pop()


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


# --------------------------------------------------------------------------- #
# Corpus
# --------------------------------------------------------------------------- #
def read_corpus():
    records = []
    for name in ("normal", "boundary", "error"):
        with (CORPUS / f"{name}.jsonl").open(encoding="utf-8") as handle:
            for line in handle:
                if line.strip():
                    records.append(json.loads(line))
    records.sort(key=lambda record: record["seq"])
    return records


def read_routes():
    return yaml_subset.load_file(ROUTES_YAML)["routes"]


# --------------------------------------------------------------------------- #
# Observation model
# --------------------------------------------------------------------------- #
class Observation:
    """One JSON object occurrence, with its exact key order preserved."""

    __slots__ = ("keys", "values")

    def __init__(self, keys, values):
        self.keys = keys
        self.values = values


class Position:
    """Everything the corpus says about one JSON position."""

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
            if not value:
                return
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
    """A set of observations that share one key set."""

    def __init__(self, keys: tuple):
        self.keys = keys
        self.order = keys
        self.present = defaultdict(int)
        self.null = defaultdict(int)
        self.count = 0
        self.optional_keys: set[str] = set()

    def state(self, key: str) -> str:
        if key in self.optional_keys:
            return "tri_state" if self.null[key] else "optional"
        return "nullable" if self.null[key] else "required"

    def add(self, observation: Observation) -> None:
        self.count += 1
        for key in observation.keys:
            if observation.values[key] is None:
                self.null[key] += 1
            else:
                self.present[key] += 1


def group_objects(objects: list[Observation]) -> list[Group]:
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


def looks_like_field_names(keys) -> bool:
    """Whether every key of an object reads as a declaration field.

    `scan.status` returns `roots` keyed by *media root path*
    (`{"fixtures/upstream": {...}}`), so that object is a map, not a struct with a
    field per library. The test is deliberately syntactic (`/`, `.`, spaces and
    non-ASCII never appear in this contract's field names) because the alternative
    — a hand-maintained list of "dynamic" positions — would drift from the corpus.
    """
    for key in keys:
        if not key:
            return False
        first = key[0]
        if not (first.isalpha() or first == "_"):
            return False
        if not all(ch.isascii() and (ch.isalnum() or ch == "_") for ch in key):
            return False
    return True


def is_subsequence(small: tuple, large: tuple) -> bool:
    iterator = iter(large)
    return all(any(item == candidate for candidate in iterator) for item in small)


def merge_groups(groups: list[Group]) -> list[Group]:
    """Fold groups whose key set is a subsequence of another group's order.

    `{"ok","played",…}` and `{"ok","ignored","played",…}` are the same response
    with one extra key: merging them yields `ignored: Option<bool>` with
    `skip_serializing_if`, which reproduces both recorded bodies exactly and keeps
    the DTO readable. Groups that cannot merge (disjoint key sets, or
    contradictory orders such as the embedded/external subtitle tracks) stay
    separate and become an untagged enum.
    """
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
                # Only the keys the smaller group never had become optional.
                # `small.keys` are a subsequence of `large.keys`, so every
                # observation in both groups carried them.
                combined.optional_keys = (set(large.keys) - set(small.keys)) | small.optional_keys
                merged[j] = combined
                del merged[i]
                changed = True
                break
            if changed:
                break
    return merged


def merge_orders(orders: list[tuple]) -> tuple[list[str], bool]:
    """Topologically merge key orders into one; returns `(order, ok)`."""
    nodes: list[str] = []
    for order in orders:
        for key in order:
            if key not in nodes:
                nodes.append(key)
    successors = {key: set() for key in nodes}
    indegree = {key: 0 for key in nodes}
    for order in orders:
        for index, early in enumerate(order):
            for late in order[index + 1 :]:
                if late not in successors[early]:
                    successors[early].add(late)
                    indegree[late] += 1
    ready = [key for key in nodes if indegree[key] == 0]
    result: list[str] = []
    while ready:
        key = ready.pop(0)
        result.append(key)
        for late in nodes:
            if late in successors[key]:
                indegree[late] -= 1
                if indegree[late] == 0:
                    ready.append(late)
    return result, len(result) == len(nodes)


# --------------------------------------------------------------------------- #
# Global fallback types
# --------------------------------------------------------------------------- #
def build_globals(records) -> dict[str, Position]:
    """Field name -> merged Position across every route.

    Used only where a local position has no type evidence (an all-`null` field,
    or a field only ever seen as `[]`). The frozen Python schema still has a
    concrete type there — `movies.actress` is TEXT, `folder_specials.save.movies`
    is a list of movie objects — and borrowing it by field name gives the DTO that
    type instead of falling back to `serde_json::Value`.
    """
    globals_: dict[str, Position] = {}

    def slot_for(key: str) -> Position:
        slot = globals_.get(key)
        if slot is None:
            slot = Position(key)
            globals_[key] = slot
        return slot

    def walk(value) -> None:
        if isinstance(value, dict):
            for child_key, child in value.items():
                # Full `record` (not just the scalar summary) so that borrowing a
                # global position also borrows its children: a route that only
                # ever returns `"movies": []` still gets a fully typed
                # `Vec<Movie>` instead of an untyped `Vec<Value>`.
                slot_for(child_key).record(child)
                walk(child)
        elif isinstance(value, list):
            for child in value:
                walk(child)

    for record in records:
        body = record["response"].get("body") or {}
        if body.get("encoding") == "utf-8-json" and body.get("text"):
            walk(json.loads(body["text"]))
    return globals_


def structure_of(position: Position, globals_: dict[str, Position], depth: int = 0) -> tuple:
    """A content signature, used to recognise routes that share one body shape.

    Deliberately structural rather than "same key set": two routes with the same
    keys but different field types must not collapse into one DTO.
    """
    if depth > 32:  # pragma: no cover - guards the recursive folder tree
        return ("deep",)
    if position.is_object:
        orders = sorted({tuple(sorted(observation.keys)) for observation in position.objects})
        parts = []
        for order in orders:
            fields = []
            for key in order:
                child = position.children[key]
                nullable = any(
                    observation.values.get(key) is None for observation in position.objects
                )
                fields.append(
                    (key, nullable, structure_of(child, globals_, depth + 1))
                )
            parts.append(tuple(fields))
        return ("object", tuple(parts))
    if position.is_array:
        element = position.elements
        if element is None:
            return ("array", "empty")
        return ("array", structure_of(element, globals_, depth + 1))
    scalars = tuple(sorted(position.scalars))
    if not scalars:
        return ("scalar", "unknown")
    return ("scalar", scalars)


# --------------------------------------------------------------------------- #
# Rust type rendering
# --------------------------------------------------------------------------- #
class Emitter:
    def __init__(self, globals_: dict[str, Position]):
        self.globals = globals_
        self.items: list[str] = []
        self.used: set[str] = set()
        #: Stack of `(key set, emitted type name)` for the structs currently being
        #: rendered. `catalog.folders` returns a *recursive* tree
        #: (`FolderNode.children: [FolderNode]`), and the corpus nests it six deep;
        #: without this the generator would unroll it six times and then loop
        #: forever through the global fallback at the leaf.
        self.wip: list[tuple[frozenset, str]] = []

    def self_reference(self, position: Position) -> str | None:
        """The enclosing type name when `position` is that same shape."""
        keys = keyset_of(position)
        if keys is None:
            return None
        for enclosing_keys, name in reversed(self.wip):
            if keys == enclosing_keys:
                return name
        return None

    def unique(self, wanted: str) -> str:
        if wanted not in self.used:
            self.used.add(wanted)
            return wanted
        index = 2
        while f"{wanted}{index}" in self.used:
            index += 1
        name = f"{wanted}{index}"
        self.used.add(name)
        return name

    def scalar_type(self, position: Position) -> str:
        scalars = set(position.scalars)
        if not scalars:
            fallback = self.globals.get(position.name)
            if fallback is not None:
                scalars = set(fallback.scalars)
        if scalars == {"bool"}:
            return "bool"
        if scalars == {"int"}:
            return "i64"
        if scalars == {"float"}:
            return "f64"
        if scalars == {"int", "float"}:
            return "crate::dto::Number"
        if scalars == {"str"}:
            return "String"
        return "serde_json::Value"

    def type_for(
        self, position: Position, wanted: str, doc: str, top_level: bool = False
    ) -> str:
        if position.is_object:
            return self.object_type(position, wanted, doc, top_level=top_level)
        if position.is_array:
            element = position.elements
            if element is None:
                fallback = self.globals.get(position.name)
                if fallback is not None:
                    element = fallback.elements
            if element is None:
                return "Vec<serde_json::Value>"
            return f"Vec<{self.type_for(element, wanted, doc)}>"
        return self.scalar_type(position)

    def child_type(self, position: Position, key: str, wanted: str, doc: str) -> str:
        """The type of `position.children[key]`.

        An all-`null` field records no type at all locally (`movies.actress` is
        `null` in every recorded row), so the *global* position of the same field
        name supplies both its scalar type and its nested shapes.
        """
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
                    return f"Vec<{recursion}>"
            return self.type_for(child, wanted, doc)
        if child.scalars:
            return self.scalar_type(child)
        fallback = self.globals.get(key)
        if fallback is None:
            return "serde_json::Value"
        return self.type_for(fallback, wanted, doc)

    def object_type(
        self, position: Position, wanted: str, doc: str, top_level: bool = False
    ) -> str:
        if not top_level and not self.wip and True:
            pass
        if not looks_like_field_names(
            {key for observation in position.objects for key in observation.keys}
        ):
            return self.map_type(position, wanted, doc)
        merged = merge_groups(group_objects(position.objects))
        if len(merged) == 1:
            return self.struct(position, merged[0], self.unique(wanted), doc)
        return self.enumeration(position, merged, self.unique(wanted), doc)

    def map_type(self, position: Position, wanted: str, doc: str) -> str:
        """A dynamic string-keyed object (a JSON map).

        The corpus has exactly one shape like this: `scan.status.roots`, keyed by
        media root path. `serde_json::Map` preserves the published order, which
        the corpus round-trip needs, and the value type is derived from every
        observed value pooled together.
        """
        pooled = Position(position.name)
        for observation in position.objects:
            for value in observation.values.values():
                pooled.record(value)
        value_name = self.unique(f"{wanted}Value")
        value_type = self.type_for(pooled, value_name, f"Value of map `{wanted}`.")
        return f"crate::dto::OrderedMap<{value_type}>"

    def struct(self, position: Position, group: Group, name: str, doc: str) -> str:
        order, ok = merge_orders([group.order])
        if not ok:  # pragma: no cover - a single order is always acyclic
            raise AssertionError(f"{name}: a single key order cannot be cyclic")
        lines = [
            f"/// {doc}",
            "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]",
            "#[serde(deny_unknown_fields)]",
            f"pub struct {name} {{",
        ]
        self.wip.append((frozenset(group.keys), name))
        for key in order:
            state = group.state(key)
            if state == "tri_state":
                lines.append(
                    '    #[serde(default, skip_serializing_if = "crate::dto::TriState::is_absent")]'
                )
            elif state == "optional":
                lines.append(
                    '    #[serde(default, skip_serializing_if = "Option::is_none")]'
                )
            inner = self.child_type(
                position, key, f"{name}{type_ident(pascal(key))}", f"`{key}` of [`{name}`]."
            )
            if state == "tri_state":
                ty = f"crate::dto::TriState<{inner}>"
            elif state in {"optional", "nullable"}:
                ty = f"Option<{inner}>"
            else:
                ty = inner
            if field_ident(key) != key:
                lines.append(f"    #[serde(rename = {rust_string(key)})]")
            lines.append(f"    pub {field_ident(key)}: {ty},")
        self.wip.pop()
        lines.append("}")
        self.items.append("\n".join(lines))
        return name

    def enumeration(self, position: Position, groups, name: str, doc: str) -> str:
        variants = []
        for index, group in enumerate(groups):
            variant_name = self.unique(f"{name}Variant{index + 1}Body")
            self.struct(
                position, group, variant_name, f"Variant {index + 1} of [`{name}`]."
            )
            variants.append((index, variant_name, group))
        lines = [
            f"/// {doc}",
            "///",
            "/// The frozen Python handler returns more than one key set for this",
            "/// endpoint, so each recorded shape is a variant. The variant structs",
            "/// use `deny_unknown_fields`, which keeps serde's untagged resolution",
            "/// exact instead of letting a narrower variant swallow extra keys.",
            "#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]",
            "#[serde(untagged)]",
            f"pub enum {name} {{",
        ]
        for index, variant_name, group in variants:
            note = ", ".join(group.order[:4])
            if len(group.order) > 4:
                note += ", …"
            lines.append(f"    /// Keys: {note}")
            lines.append(f"    Variant{index + 1}({variant_name}),")
        lines.append("}")
        self.items.append("\n".join(lines))
        return name


def emit_response(emitter: "Emitter", position: Position, name: str, doc: str) -> str:
    """Render one route group's response type and append its alias target."""
    if position.is_array:
        element = position.elements
        if element is None:
            return "Vec<serde_json::Value>"
        inner = emitter.type_for(element, f"{name}Item", f"One element of `{name}`.")
        return f"Vec<{inner}>"
    return emitter.type_for(position, name, doc)


# --------------------------------------------------------------------------- #
# Driver
# --------------------------------------------------------------------------- #
def main() -> int:
    records = read_corpus()
    known = {route["id"] for route in read_routes()}

    body_by_route: dict[str, dict[int, list]] = defaultdict(lambda: defaultdict(list))
    for record in records:
        body = record["response"].get("body") or {}
        if body.get("encoding") != "utf-8-json" or not body.get("text"):
            continue
        route_id = record["route_id"]
        if route_id not in known:  # pragma: no cover - corpus and contract agree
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

    # Routes that deliberately share one DTO (`MovieListResponse` is returned by
    # `catalog.movies`, `catalog.favorites`, `catalog.search`,
    # `catalog.review_queue.list` and `user_state.recent_watched`). Their recorded
    # bodies differ only in which optional fields happened to be populated, so all
    # their observations are pooled into one Position and the union type reproduces
    # every recorded body.
    pooled: dict[str, Position] = {}
    by_name: dict[str, list[str]] = defaultdict(list)
    for route_id in sorted(positions):
        override = NAME_OVERRIDES.get(route_id)
        if override is None:
            continue
        by_name[override].append(route_id)
        target = pooled.get(override)
        if target is None:
            target = Position(override)
            pooled[override] = target
        for record in records:
            body = record["response"].get("body") or {}
            if record["route_id"] != route_id or body.get("encoding") != "utf-8-json":
                continue
            if record["response"]["status"] in ENVELOPE_STATUSES or not body.get("text"):
                continue
            target.record(json.loads(body["text"]))

    seen_names: set[str] = set()
    emitter = Emitter(build_globals(records))
    aliases: list[str] = []
    emitted: dict[tuple, str] = {}
    for name, route_ids in sorted(by_name.items()):
        position = pooled[name]
        doc = f"Response body of {', '.join(f'`{r}`' for r in route_ids)}."
        ty = emit_response(emitter, position, name, doc)
        emitted[structure_of(position, emitter.globals)] = ty
        if ty != name:
            aliases.append(f"pub type {name} = {ty};")
        for route_id in route_ids:
            seen_names.add(route_id)

    for route_id in sorted(positions):
        if route_id in seen_names:
            continue
        position = positions[route_id]
        name = f"{type_ident(pascal(route_id))}Response"
        signature = structure_of(position, emitter.globals)
        if signature in emitted:
            aliases.append(f"pub type {name} = {emitted[signature]};")
            continue
        doc = f"Response body of `{route_id}` (03-contracts.md section 1)."
        ty = emit_response(emitter, position, name, doc)
        emitted[signature] = ty
        if ty != name:
            aliases.append(f"pub type {name} = {ty};")

    header = [
        "// This file is generated by tools/generate_dtos.py from fixtures/http-corpus.",
        "// Do not edit it by hand: re-run the generator instead.",
        "//",
        "// Source data: fixtures/http-corpus/{normal,boundary,error}.jsonl (task card A6,",
        "// baseline commit 7975fff6be395f3505728a189ac67b1c86ff1b74),",
        f"// {len(records)} records covering {len(positions)} routes with a JSON success body.",
        "// Field order is the contract (03-contracts.md section 1.2), so each struct's",
        "// field list is the recorded key order, not an alphabetised one.",
        "",
        "#![allow(clippy::struct_field_names)]",
        "// A few untagged enums mix one wide body with a one-field error body",
        "// (`javdb_fetch` returns either the full record or `{\"error\": …}`). Boxing",
        "// the wide variant would change the deserialization target for no benefit:",
        "// these types are parsed once per request and never stored.",
        "#![allow(clippy::large_enum_variant)]",
        "",
        "use serde::{Deserialize, Serialize};",
        "",
    ]
    body = "\n\n".join(emitter.items) + "\n\n" + "\n".join(sorted(set(aliases))) + "\n"
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("\n".join(header) + "\n" + body, encoding="utf-8")
    format_generated(OUT)
    print(
        f"wrote {OUT.relative_to(REPO)} "
        f"({len(OUT.read_text(encoding='utf-8').splitlines())} lines, "
        f"{len(emitter.items)} types, {len(positions)} routes)"
    )
    return 0


def format_generated(path: Path) -> None:
    """Runs `rustfmt` on the generated file.

    A few untagged enums and deeply nested DTOs exceed rustfmt's one-line width;
    formatting here makes the generator and `cargo fmt --check` agree, so
    regeneration is idempotent instead of fighting the formatter.
    """
    result = subprocess.run(
        ["rustfmt", "--edition", "2021", "--quiet", str(path)],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise SystemExit(
            f"rustfmt failed on {path}: {result.stderr.strip() or result.stdout.strip()}"
        )


if __name__ == "__main__":
    raise SystemExit(main())
