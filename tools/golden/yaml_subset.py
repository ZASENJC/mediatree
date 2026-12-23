"""Minimal dependency-free YAML subset reader used by the A1 golden tooling.

``contracts/routes.yaml`` is written in a deliberately small YAML subset so that a
real parser and this module agree on it, and so the golden tooling keeps running
under ``python3.11 -I`` on a machine without PyYAML
(docs/rust-refactor/08-verification.md section 3).

Supported:
  * block mappings and block sequences (indentation-based nesting),
  * flow sequences ``[a, b]`` and flow mappings ``{a: b, c: [d]}``, nestable,
  * quoted (single/double) and plain scalars, ``null``/``~``, ``true``/``false``,
    integers and floats,
  * ``#`` comments, but only when preceded by whitespace so URLs keep their ``#``.

Not supported (and not used by the contract): anchors, aliases, merge keys, tags,
block scalars (``|`` / ``>``), multiple documents, complex keys.

The parser is strict: it raises ``YamlSubsetError`` on anything it does not
understand instead of guessing, so a malformed contract fails loudly in the
validators rather than being half-read.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path


class YamlSubsetError(ValueError):
    """Raised when the input is outside the supported YAML subset."""


@dataclass
class _Line:
    indent: int
    text: str
    lineno: int


def loads(text: str) -> object:
    """Parse ``text`` into Python objects (dicts, lists, scalars)."""
    lines = _tokenize(text)
    if not lines:
        return None
    value, index = _parse_node(lines, 0)
    if index != len(lines):
        raise YamlSubsetError(f"line {lines[index].lineno}: unexpected content {lines[index].text!r}")
    return value


def load_file(path: str | Path) -> object:
    return loads(Path(path).read_text(encoding="utf-8"))


# --------------------------------------------------------------------------- #
# Tokenizer
# --------------------------------------------------------------------------- #


def _strip_comment(line: str) -> str:
    quote: str | None = None
    for index, char in enumerate(line):
        if quote:
            if char == quote:
                quote = None
            continue
        if char in {"'", '"'}:
            quote = char
            continue
        if char == "#" and (index == 0 or line[index - 1] in " \t"):
            return line[:index]
    return line


def _tokenize(text: str) -> list[_Line]:
    result: list[_Line] = []
    for lineno, raw in enumerate(text.splitlines(), start=1):
        line = _strip_comment(raw).rstrip()
        if not line.strip():
            continue
        stripped = line.lstrip(" ")
        if stripped.startswith("\t"):
            raise YamlSubsetError(f"line {lineno}: tabs are not allowed for indentation")
        result.append(_Line(len(line) - len(stripped), stripped, lineno))
    return result


# --------------------------------------------------------------------------- #
# Parser
# --------------------------------------------------------------------------- #


def _parse_node(lines: list[_Line], index: int) -> tuple[object, int]:
    node = lines[index]
    if node.text.startswith("-"):
        return _parse_sequence(lines, index, node.indent)
    return _parse_mapping(lines, index, node.indent)


def _parse_mapping(lines: list[_Line], index: int, indent: int) -> tuple[dict, int]:
    result: dict = {}
    while index < len(lines) and lines[index].indent == indent and not lines[index].text.startswith("-"):
        line = lines[index]
        key, has_value, value_text = _split_key(line.text)
        if not has_value:
            raise YamlSubsetError(f"line {line.lineno}: expected 'key: value', got {line.text!r}")
        index += 1
        result[key] = None
        result[key], index = _value_after_key(result, key, value_text, lines, index, indent)
    return result, index


def _value_after_key(
    mapping: dict,
    key: str,
    value_text: str,
    lines: list[_Line],
    index: int,
    parent_indent: int,
) -> tuple[object, int]:
    if value_text:
        return _scalar(value_text), index
    if index < len(lines) and lines[index].indent > parent_indent:
        return _parse_node(lines, index)
    return None, index


def _parse_sequence(lines: list[_Line], index: int, indent: int) -> tuple[list, int]:
    items: list = []
    while index < len(lines) and lines[index].indent == indent and lines[index].text.startswith("-"):
        line = lines[index]
        rest = line.text[1:].strip()
        index += 1
        if not rest:
            if index < len(lines) and lines[index].indent > indent:
                value, index = _parse_node(lines, index)
            else:
                value = None
            items.append(value)
            continue
        key, has_value, value_text = _split_key(rest)
        if not has_value:
            items.append(_scalar(rest))
            continue
        item: dict = {key: None}
        item_indent = indent + 2
        item[key], index = _value_after_key(item, key, value_text, lines, index, item_indent)
        if index < len(lines) and lines[index].indent == item_indent and not lines[index].text.startswith("-"):
            extra, index = _parse_mapping(lines, index, item_indent)
            item.update(extra)
        items.append(item)
    return items, index


def _split_key(text: str) -> tuple[str, bool, str]:
    """Split ``key: value`` respecting quotes and flow collections."""
    quote: str | None = None
    depth = 0
    for position, char in enumerate(text):
        if quote:
            if char == quote:
                quote = None
            continue
        if char in {"'", '"'}:
            quote = char
            continue
        if char in "[{":
            depth += 1
            continue
        if char in "]}":
            depth -= 1
            continue
        if char == ":" and depth == 0:
            following = text[position + 1: position + 2]
            if following in {"", " "}:
                return _scalar(text[:position].strip()), True, text[position + 1:].strip()
    return text.strip(), False, ""


def _scalar(raw: str) -> object:
    text = raw.strip()
    if not text:
        return None
    if text in {"null", "~"}:
        return None
    lowered = text.lower()
    if lowered in {"true", "false"}:
        return lowered == "true"
    if text.startswith("["):
        if not text.endswith("]"):
            raise YamlSubsetError(f"unterminated flow sequence: {text!r}")
        inner = text[1:-1].strip()
        return [] if not inner else [_scalar(part) for part in _split_flow(inner)]
    if text.startswith("{"):
        if not text.endswith("}"):
            raise YamlSubsetError(f"unterminated flow mapping: {text!r}")
        inner = text[1:-1].strip()
        result: dict = {}
        if inner:
            for part in _split_flow(inner):
                key, has_value, value = _split_key(part)
                if not has_value:
                    raise YamlSubsetError(f"flow mapping entry without ':': {part!r}")
                result[key] = _scalar(value) if value else None
        return result
    if len(text) >= 2 and text[0] == text[-1] and text[0] in {"'", '"'}:
        return text[1:-1]
    try:
        return int(text)
    except ValueError:
        pass
    try:
        return float(text)
    except ValueError:
        pass
    return text


def _split_flow(text: str) -> list[str]:
    parts: list[str] = []
    depth = 0
    quote: str | None = None
    current = ""
    for char in text:
        if quote:
            current += char
            if char == quote:
                quote = None
            continue
        if char in {"'", '"'}:
            quote = char
            current += char
            continue
        if char in "[{":
            depth += 1
        elif char in "]}":
            depth -= 1
        if char == "," and depth == 0:
            parts.append(current)
            current = ""
            continue
        current += char
    if current.strip():
        parts.append(current)
    return parts
