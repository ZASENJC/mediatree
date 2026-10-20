#!/usr/bin/env python3.11
"""ADR-004 evidence: lookaround → non-lookaround rewrite equivalence for B1.

``anime_naming.py`` and ``title_match.py`` are frozen Python sources. Five of
their twelve regexes use lookaround, which the ``regex`` crate cannot express
and ``fancy-regex`` is forbidden for (ADR-004, catastrophic backtracking).

This script does two things, and *both* are part of the acceptance evidence:

1. It defines, for each of the five patterns, the **correct** rewrite
   (capture group + manual boundary check + explicit continuation cursor) and
   asserts it is byte-identical to Python on
     * the whole committed golden corpus (``fixtures/golden/naming/inputs.json``),
     * a deterministic random-corpus fuzz run (seed 20251021).
   Comparison is on ``finditer`` spans *and* on ``sub`` output, because the
   call sites use both ``search``/``finditer`` and ``sub``.

2. It also defines the **tempting but wrong** rewrite for each pattern (the
   "just turn ``(?=X)`` into ``(X)`` and put it back" trick) and reports where
   it diverges. This is why the spec does not hand-wave the port: the naive
   translation is *not* equivalent, and the difference is reachable with real
   release names.

Usage
-----
    python3.11 -I tools/golden/naming_rewrites.py

Exit code 0 means every correct rewrite matched Python everywhere and every
naive rewrite was detected as divergent on at least one input.
"""

from __future__ import annotations

import json
import random
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
INPUTS = REPO_ROOT / "fixtures/golden/naming/inputs.json"

# ─────────────────────────────────────────────────────────────────────────────
# Shared helpers: the "manual scan" algorithm that replaces every lookaround.
# ─────────────────────────────────────────────────────────────────────────────


def manual_scan(body, text, accept, replacement=None):
    """Enumerate ``body`` matches the way Python's engine would after a
    successful lookahead, and apply ``replacement`` to accepted matches.

    ``body`` is the lookaround-free skeleton (what is left after the
    lookarounds are removed). ``accept(text, match)`` re-applies the removed
    lookarounds by hand and returns the *real* match (a match object over the
    same span) or ``None``.

    Two independent cursors are required, and this is the part that the naive
    "capture the lookahead" translation gets wrong:

    * ``search_at`` — where the next ``body.search`` starts. On a rejected
      candidate it advances by exactly one character from the candidate start
      (a rejected candidate may still be the prefix of a later valid match).
    * ``copied_upto`` — how much of the input has already been emitted. It only
      moves when a match is *accepted*, never when a candidate is rejected.
    """
    spans: list[tuple[int, int]] = []
    out: list[str] = []
    search_at = 0
    copied_upto = 0
    while search_at <= len(text):
        candidate = body.search(text, search_at)
        if candidate is None:
            break
        accepted = accept(text, candidate)
        if accepted is not None:
            spans.append(accepted.span())
            if replacement is not None:
                out.append(text[copied_upto : accepted.start()])
                out.append(replacement)
                copied_upto = accepted.end()
            search_at = (
                accepted.end()
                if accepted.end() > accepted.start()
                else accepted.start() + 1
            )
        else:
            search_at = candidate.start() + 1
    if replacement is not None:
        out.append(text[copied_upto:])
        return spans, "".join(out)
    return spans, None


# ─────────────────────────────────────────────────────────────────────────────
# L1 / L2 — JAV explicit codes
#   (?i)(?<![A-Z0-9])([A-Z]{2,}\d*)[-_](\d{2,6})(?![A-Z0-9])
#   (?i)(?<![A-Z0-9])([A-Z]{2,})(\d{3,6})(?![A-Z0-9])
# ─────────────────────────────────────────────────────────────────────────────

PY_L1 = re.compile(r"(?i)(?<![A-Z0-9])([A-Z]{2,}\d*)[-_](\d{2,6})(?![A-Z0-9])")
PY_L2 = re.compile(r"(?i)(?<![A-Z0-9])([A-Z]{2,})(\d{3,6})(?![A-Z0-9])")
BODY_L1 = re.compile(r"(?i)([A-Z]{2,}\d*)[-_](\d{2,6})")
BODY_L2 = re.compile(r"(?i)([A-Z]{2,})(\d{3,6})")

# Python's re.IGNORECASE folds exactly these extra code points into [A-Z]
# (measured exhaustively over U+0000..U+10FFFF: see the spec, §7).
_EXTRA_UPPER = {"\u0130", "\u0131", "\u017f", "\u212a"}  # İ ı ſ K
_JAV_BLOCK = _EXTRA_UPPER | set(
    "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
)


def _accept_jav(text, match):
    start, end = match.span()
    if start > 0 and text[start - 1] in _JAV_BLOCK:
        return None
    if end < len(text) and text[end] in _JAV_BLOCK:
        return None
    return match


def jav_spans(py_pattern, body, text):
    return [m.span() for m in py_pattern.finditer(text)], manual_scan(
        body, text, _accept_jav
    )[0]


# ─────────────────────────────────────────────────────────────────────────────
# L3 — TMDB malformed token
#   (?i)\btmdb(?:id)?[\s:=._-]*(?:movie|tv|m|t)?[\s:=._-]*(?=$|[\s\]\)\}\-_])
# ─────────────────────────────────────────────────────────────────────────────

PY_L3 = re.compile(
    r"(?i)\btmdb(?:id)?[\s:=._-]*(?:movie|tv|m|t)?[\s:=._-]*(?=$|[\s\]\)\}\-_])"
)
HEAD_L3 = re.compile(r"(?i)\btmdb(?:id)?")
_ID_L3 = re.compile(r"(?i)id")
_RUN_L3 = re.compile(r"[\s:=._-]")
_QUAL_L3 = re.compile(r"(?i)(?:movie|tv|m|t)")
_TAIL_L3 = re.compile(r"[\s\]\)\}\-_]")


def _run_end(text, pos):
    n = 0
    while pos + n < len(text) and _RUN_L3.match(text[pos + n]):
        n += 1
    return pos + n


def _l3_candidate_ends(text, start):
    """Yield body ends in Python's *backtracking* order.

    Python tries the greedy ``[...]*`` runs longest-first and gives characters
    back one at a time; the second run is given back before the optional
    ``movie|tv|m|t`` group, which in turn is given back before the first run.
    A rewrite that only captures the single delimiter character is therefore
    not equivalent (see ``naive_l3_sub`` below).
    """
    for with_id in (True, False):
        after_head = start + 4 + (2 if with_id else 0)
        if with_id and text[start + 4 : start + 6].lower() != "id":
            continue
        run1_end = _run_end(text, after_head)
        for k1 in range(run1_end - after_head, -1, -1):
            pos = after_head + k1
            for with_qual in (True, False):
                if with_qual:
                    qual = _QUAL_L3.match(text, pos)
                    if qual is None:
                        continue
                    after_qual = qual.end()
                else:
                    after_qual = pos
                run2_end = _run_end(text, after_qual)
                for k2 in range(run2_end - after_qual, -1, -1):
                    end = after_qual + k2
                    if end == len(text) or _TAIL_L3.match(text[end]):
                        yield (start, end)
                        break
                else:
                    continue
                break
            else:
                continue
            break


def l3_spans(text):
    out: list[tuple[int, int]] = []
    search_at = 0
    while search_at <= len(text):
        head = HEAD_L3.search(text, search_at)
        if head is None:
            break
        picked = None
        for span in _l3_candidate_ends(text, head.start()):
            picked = span
            break
        if picked is None:
            search_at = head.start() + 1
        else:
            out.append(picked)
            search_at = picked[1] if picked[1] > picked[0] else picked[0] + 1
    return out


def l3_sub(text):
    spans = l3_spans(text)
    out, copied = [], 0
    for start, end in spans:
        out.append(text[copied:start])
        out.append(" ")
        copied = end
    out.append(text[copied:])
    return "".join(out)


# ─────────────────────────────────────────────────────────────────────────────
# L4 — EPISODE_HINT_PATTERN's "[nn]" branch
#   \[\s*\d{1,4}\s*\](?=\[[^\]]+\])
# ─────────────────────────────────────────────────────────────────────────────

PY_L4 = re.compile(r"\[\s*\d{1,4}\s*\](?=\[[^\]]+\])")
BODY_L4 = re.compile(r"\[\s*\d{1,4}\s*\]")
_NEXT_BRACKET = re.compile(r"\[[^\]]+\]")


def _accept_l4(text, match):
    return match if _NEXT_BRACKET.match(text, match.end()) else None


def l4_spans(text):
    return manual_scan(BODY_L4, text, _accept_l4)[0]


def l4_sub(text):
    return manual_scan(BODY_L4, text, _accept_l4, " ")[1]


# ─────────────────────────────────────────────────────────────────────────────
# L5 — STANDALONE_EPISODE_NUMBER_PATTERN
#   (?<![a-zA-Z0-9_\u4e00-\u9fff\u3040-\u30ff])\b\d{1,3}\b(?!\d)
# ─────────────────────────────────────────────────────────────────────────────

PY_L5 = re.compile(r"(?<![a-zA-Z0-9_\u4e00-\u9fff\u3040-\u30ff])\b\d{1,3}\b(?!\d)")
BODY_L5 = re.compile(r"\b\d{1,3}\b")
_NOT_L5 = re.compile(r"[a-zA-Z0-9_\u4e00-\u9fff\u3040-\u30ff]")


def _accept_l5(text, match):
    if match.start() > 0 and _NOT_L5.match(text[match.start() - 1]):
        return None
    if match.end() < len(text) and text[match.end()].isdigit():
        return None
    return match


def l5_spans(text):
    return manual_scan(BODY_L5, text, _accept_l5)[0]


def l5_sub(text):
    return manual_scan(BODY_L5, text, _accept_l5, " ")[1]


# ─────────────────────────────────────────────────────────────────────────────
# The tempting-but-wrong rewrites (documented as WRONG in the spec)
# ─────────────────────────────────────────────────────────────────────────────

_WRONG_L1 = re.compile(r"(?i)([A-Z]{2,}\d*)[-_](\d{2,6})")  # no boundary check at all
_WRONG_L2 = re.compile(r"(?i)([A-Z]{2,})(\d{3,6})")           # no boundary check at all
_WRONG_L3 = re.compile(
    r"(?i)\btmdb(?:id)?[\s:=._-]*(?:movie|tv|m|t)?[\s:=._-]*(?:([\s\]\)\}\-_])|$)"
)
_WRONG_L4 = re.compile(r"\[\s*\d{1,4}\s*\](\[[^\]]+\])")
_WRONG_L5 = re.compile(r"(?:^|([^a-zA-Z0-9_\u4e00-\u9fff\u3040-\u30ff]))\b(\d{1,3})\b")


def naive_l1_spans(text):
    return [m.span() for m in _WRONG_L1.finditer(text)]


def naive_l2_spans(text):
    return [m.span() for m in _WRONG_L2.finditer(text)]


def naive_l3_sub(text):
    return _WRONG_L3.sub(lambda m: " " + (m.group(1) or ""), text)


def naive_l4_sub(text):
    return _WRONG_L4.sub(lambda m: " " + m.group(1), text)


def naive_l5_sub(text):
    return _WRONG_L5.sub(lambda m: (m.group(1) or "") + " ", text)


# ─────────────────────────────────────────────────────────────────────────────
# Corpus
# ─────────────────────────────────────────────────────────────────────────────

_ALPHABET = (
    list("ABPSsMKXx0123456789-_ .:=[](){}")
    + ["ſ", "İ", "ı", "\u212a"]
    + ["番", "剧", "第", "话", "集", "あ", "ア", "한", "ㄅ", "Ⅷ", "é", "\u0301",
       "\u200d", "\u3000", "\u00a0", "\t", "\n", "\r", "#", "＃", "０", "１", "①"]
    + ["tmdb", "tmdbid", "movie", "tv", "m", "t", " ", "[01]", "[02]",
       "[1080p]", "[x265]"]
)
_TEMPLATES = [
    "[{0}][{1}]", "[{0}] [{1}]", "[{0}][{1}][{2}]", "tmdb{0}{1}", "{0} tmdb {1}",
    "tmdb{0}id {1}", "tmdb {0} {1}", "tmdb:{0}:{1}", "tmdb.{0}.{1}",
    "{0}-{1}-{2}", "{0}_{1}", "{0} {1} {2}", "{0}[{1}]", "{0}.{1}.{2}",
    "第{0}话", "{0}＃{1}",
]


def build_corpus() -> list[str]:
    corpus: set[str] = set()
    if INPUTS.exists():
        payload = json.loads(INPUTS.read_text(encoding="utf-8"))
        for case in payload.get("filename_cases", []):
            corpus.add(case["name"])
        for pair in payload.get("title_match_pairs", []):
            corpus.add(pair["scraped"])
            corpus.add(pair["folder"])
        for case in payload.get("search_query_cases", []):
            corpus.add(case["raw_title"])
        for case in payload.get("season_cases", []):
            corpus.add(case["folder_name"])
        for case in payload.get("episode_token_cases", []):
            corpus.add(case)
    rng = random.Random(20251021)

    def rand(n: int) -> str:
        return "".join(rng.choice(_ALPHABET) for _ in range(n))

    for _ in range(4000):
        corpus.add(rand(rng.randint(1, 14)))
    for template in _TEMPLATES:
        slots = template.count("{0}") + template.count("{1}") + template.count("{2}")
        for _ in range(300):
            args = [rand(rng.randint(0, 3)) for _ in range(slots)]
            corpus.add(template.format(*args))
    return sorted(item for item in corpus if item)


# ─────────────────────────────────────────────────────────────────────────────
# Runner
# ─────────────────────────────────────────────────────────────────────────────


def main() -> int:
    corpus = build_corpus()
    failures: list[str] = []

    def check(tag: str, ok: bool, detail: str) -> None:
        if not ok:
            failures.append(f"[{tag}] {detail}")

    naive_hits = {"L1": 0, "L2": 0, "L3": 0, "L4": 0, "L5": 0}

    for text in corpus:
        # L1 / L2: span + capture equality
        py = [(m.span(), m.group(1), m.group(2)) for m in PY_L1.finditer(text)]
        rw_spans = manual_scan(BODY_L1, text, _accept_jav)[0]
        rw = []
        for start, end in rw_spans:
            m = BODY_L1.match(text, start)
            rw.append((m.span(), m.group(1), m.group(2)))
        check("L1", py == rw, f"{text!r} py={py} rw={rw}")
        if [m.span() for m in _WRONG_L1.finditer(text)] != [item[0] for item in py]:
            naive_hits["L1"] += 1

        py2 = [(m.span(), m.group(1), m.group(2)) for m in PY_L2.finditer(text)]
        rw2_spans = manual_scan(BODY_L2, text, _accept_jav)[0]
        rw2 = []
        for start, end in rw2_spans:
            m = BODY_L2.match(text, start)
            rw2.append((m.span(), m.group(1), m.group(2)))
        check("L2", py2 == rw2, f"{text!r} py={py2} rw={rw2}")
        if [m.span() for m in _WRONG_L2.finditer(text)] != [item[0] for item in py2]:
            naive_hits["L2"] += 1

        # L3: finditer spans + sub()
        check(
            "L3-spans",
            [m.span() for m in PY_L3.finditer(text)] == l3_spans(text),
            f"{text!r} py={[m.span() for m in PY_L3.finditer(text)]} rw={l3_spans(text)}",
        )
        if PY_L3.sub(" ", text) != l3_sub(text):
            failures.append(f"[L3-sub] {text!r}")
        # The naive "capture the delimiter and put it back" rewrite happens to
        # agree on sub() output, but its *spans* differ (the delimiter is
        # consumed), which changes every downstream position computation.
        if [m.span() for m in _WRONG_L3.finditer(text)] != [m.span() for m in PY_L3.finditer(text)]:
            naive_hits["L3"] += 1

        # L4: finditer spans + sub()
        check(
            "L4-spans",
            [m.span() for m in PY_L4.finditer(text)] == l4_spans(text),
            f"{text!r}",
        )
        if PY_L4.sub(" ", text) != l4_sub(text):
            failures.append(f"[L4-sub] {text!r}")
        if (PY_L4.sub(" ", text) != naive_l4_sub(text)
                or [m.span() for m in _WRONG_L4.finditer(text)] != [m.span() for m in PY_L4.finditer(text)]):
            naive_hits["L4"] += 1

        # L5: finditer spans + sub()
        check(
            "L5-spans",
            [m.span() for m in PY_L5.finditer(text)] == l5_spans(text),
            f"{text!r}",
        )
        if PY_L5.sub(" ", text) != l5_sub(text):
            failures.append(f"[L5-sub] {text!r} py={PY_L5.sub(' ', text)!r} rw={l5_sub(text)!r}")
        # Same story as L3: sub() output coincides, spans do not (the leading
        # character gets folded into the match by the naive rewrite).
        if [m.span() for m in _WRONG_L5.finditer(text)] != [m.span() for m in PY_L5.finditer(text)]:
            naive_hits["L5"] += 1

    print(f"corpus strings        : {len(corpus)}")
    print(f"correct-rewrite errors: {len(failures)}")
    for line in failures[:10]:
        print("   ", line)
    print("naive-rewrite divergences (proof the naive translation is wrong):")
    for tag, count in naive_hits.items():
        print(f"    {tag}: {count} strings")

    naive_all = all(count > 0 for count in naive_hits.values())
    if not naive_all:
        print("ERROR: a naive rewrite was never detected as divergent; the"
              " equivalence argument would be unproven", file=sys.stderr)
        return 2
    if failures:
        print("ERROR: a correct rewrite diverged from Python", file=sys.stderr)
        return 1
    print("RESULT: all five rewrites are byte-identical to Python on this corpus,"
          " and every naive translation is demonstrably wrong.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
