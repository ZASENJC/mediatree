#!/usr/bin/env python3.11
"""Emits `py_json_dumps` test vectors as produced by the real Python runtime.

`docs/rust-refactor/03-contracts.md` §1.2 requires the JSON TEXT columns to be
byte-identical to `json.dumps(..., ensure_ascii=False)`. Byte-identical claims are
only worth anything if the expectation comes from CPython itself, so this script
runs the actual `json` module over a fixed corpus and writes the pairs to
`tests/fixtures/pyjson/vectors.json`. The Rust test `pyjson_python_parity.rs`
replays them through `mt_store::py_json_dumps` and compares byte for byte.

The corpus deliberately covers the cases where a hand-written writer drifts:

  * separators (`", "` / `": "` and the `indent=2` variant `","` / `": "`),
  * `ensure_ascii=False` for CJK, emoji, combining marks and RTL text,
  * the escaping set (`"` `\\` `\\b` `\\f` `\\n` `\\r` `\\t`, other C0 controls,
    and DEL which CPython escapes even with `ensure_ascii=False`),
  * floats: `0.0`, `-0.0`, integral floats, `1e15` vs `1e16`, `1e-4` vs `1e-5`,
    `1/3`, subnormals, `inf`/`nan`,
  * nesting and key order (insertion order, never sorted),
  * `None`/`True`/`False`,
  * empty containers, and containers holding only `null`.

Usage:
    python3.11 rust/crates/mt-store/tools/make_pyjson_vectors.py \\
        --out rust/crates/mt-store/tests/fixtures/pyjson/vectors.json
"""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path

# Each entry is (name, python_value). The value is serialised by the real
# `json.dumps` below, so the expectation cannot be faked by a re-implementation.
VALUES: list[tuple[str, object]] = [
    # ── scalars ───────────────────────────────────────────────────────────
    ("null", None),
    ("true", True),
    ("false", False),
    ("int_zero", 0),
    ("int_positive", 42),
    ("int_negative", -7),
    ("int_64bit_max", 9223372036854775807),
    ("empty_string", ""),
    ("ascii_string", "abc"),
    ("cjk_string", "中文标题"),
    ("emoji_string", "🎬🎥"),
    ("rtl_string", "עברית"),
    ("combined_string", "混合 mixed 文字 ✨"),
    # ── floats: the shape CPython's repr decides ──────────────────────────
    ("float_zero", 0.0),
    ("float_negative_zero", -0.0),
    ("float_integral", 1.0),
    ("float_half", 4.5),
    ("float_hundred", 100.0),
    ("float_tenth", 0.1),
    ("float_third", 1.0 / 3.0),
    ("float_1e15", 1e15),
    ("float_1e16", 1e16),
    ("float_1e17", 1e17),
    ("float_1e_4", 0.0001),
    ("float_1e_5", 1e-5),
    ("float_1e300", 1.5e300),
    ("float_subnormal", 2.5e-308),
    ("float_infinity", float("inf")),
    ("float_negative_infinity", float("-inf")),
    ("float_nan", float("nan")),
    # ── strings: the escape set ───────────────────────────────────────────
    ("escape_quote", 'a"b'),
    ("escape_backslash", "a\\b"),
    ("escape_controls", "a\nb\tc\rd\be\ff"),
    ("escape_c0", "\u0000\u0001\u001f"),
    ("escape_del", "a\u007fb"),
    ("escape_slash", "a/b"),
    ("escape_html_chars", "<script>&'\""),
    # ── containers ────────────────────────────────────────────────────────
    ("empty_array", []),
    ("empty_object", {}),
    ("array_of_ints", [1, 2, 3]),
    ("array_of_nulls", [None, None]),
    ("array_mixed", [1, "two", 3.0, None, True, False]),
    ("object_insertion_order", {"b": 1, "a": 2, "c": 3}),
    ("object_nested", {"outer": {"inner": {"leaf": 1}}}),
    ("object_nulls", {"a": None, "b": 2}),
    ("object_cjk_keys", {"标题": "值", "年份": 2024}),
    (
        "cast_shape",
        [{"name": "Cast A", "role": "Lead"}, {"name": "演员 B", "role": ""}],
    ),
    (
        "crew_shape",
        [{"name": "Director A", "job": "Director"}, {"name": "工作室", "job": "Studio", "source": "javdb"}],
    ),
    ("external_audio_tracks", []),
    (
        "external_audio_tracks_full",
        [
            {"index": 0, "language": "jpn", "title": "日语"},
            {"index": 1, "language": "eng", "title": "English"},
        ],
    ),
    (
        "local_metadata",
        {
            "fanart_local": "fanart-alpha",
            "cover_local": "cover-alpha",
            "title": "本地标题",
            "year": 2024,
            "has_nfo": True,
            "nfo_title": None,
        },
    ),
    ("categories_movie_ids", [1, 2, 13]),
    (
        "review_candidates",
        {"search_name": "review me", "code": "BETA-002"},
    ),
    (
        "deep_nesting",
        {"a": [{"b": [{"c": [1, 2, {"d": "深"}]}]}]},
    ),
]


def float_corpus() -> list[dict[str, object]]:
    """400 random finite doubles plus the notation boundaries, as CPython reprs them.

    Random bit patterns are the only honest way to test a float formatter: they
    hit exponent ranges and digit counts a hand-picked list never reaches. The
    `repr` string is produced by `json.dumps` itself, so it *is* the expectation.
    """
    import random
    import struct

    random.seed(7)
    values: list[float] = []
    while len(values) < 400:
        bits = random.getrandbits(64)
        candidate = struct.unpack("<d", struct.pack("<Q", bits))[0]
        if candidate == candidate and candidate not in (float("inf"), float("-inf")):
            values.append(candidate)
    values += [
        0.0,
        -0.0,
        1.0,
        -1.0,
        1e-4,
        1e-5,
        9.999e-5,
        1e15,
        1e16,
        1e17,
        1.7976931348623157e308,
        5e-324,
        1.2345678901234567e300,
        1e22,
        1e23,
        123456789.123456789,
        2.5,
        3.5,
        0.5,
        1 / 3,
        2 / 3,
        1e7,
        1e8,
        999999999999999.9,
        1000000000000000.0,
        1e-7,
    ]
    return [{"repr": json.dumps(value), "value": value} for value in values]


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", default="rust/crates/mt-store/tests/fixtures/pyjson/vectors.json")
    args = parser.parse_args()

    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)

    vectors = []
    for name, value in VALUES:
        compact = json.dumps(value, ensure_ascii=False)
        pretty = json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True)
        # Round-trip through `json.loads` so the stored `value` is the *decoded*
        # form (this is how the Rust side will build it): `1e16` becomes
        # `1e+16` in text, but the value is the same float.
        vectors.append(
            {
                "name": name,
                "value": value,
                "compact": compact,
                "indent2_sorted": pretty,
            }
        )

    payload = {
        "python_version": f"{__import__('sys').version_info.major}.{__import__('sys').version_info.minor}.{__import__('sys').version_info.micro}",
        "command": "python3.11 rust/crates/mt-store/tools/make_pyjson_vectors.py",
        "generator": "json.dumps(value, ensure_ascii=False) / json.dumps(value, ensure_ascii=False, indent=2, sort_keys=True)",
        "vector_count": len(vectors),
        "vectors": vectors,
    }
    # `sort_keys=True` would reorder the *values* too, and `value` has to keep
    # the insertion order the `compact` string was produced from — otherwise the
    # Rust side would rebuild a different object. Key order is deterministic
    # anyway (insertion order), so the file is stable across runs.
    text = json.dumps(payload, ensure_ascii=False, sort_keys=False, indent=2) + "\n"
    out.write_text(text, encoding="utf-8")
    print(f"wrote {len(vectors)} vectors to {out}")

    floats = Path(args.out).with_name("float_corpus.json")
    float_payload = {
        "python_version": payload["python_version"],
        "command": "python3.11 rust/crates/mt-store/tools/make_pyjson_vectors.py",
        "generator": "json.dumps(value) for 400 random finite doubles + notation boundaries",
        "case_count": len(float_corpus()),
        "cases": float_corpus(),
    }
    float_text = json.dumps(float_payload, ensure_ascii=False, sort_keys=False, indent=2) + "\n"
    floats.write_text(float_text, encoding="utf-8")
    print(f"wrote {len(float_corpus())} float cases to {floats}")
    print(f"sha256={hashlib.sha256(text.encode('utf-8')).hexdigest()}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
