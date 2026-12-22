#!/usr/bin/env python3
"""Compare mt-naming with the frozen Python code on randomly mutated file names.

    cargo build --release -p mt-naming --example probe
    python3 rust/crates/mt-naming/tools/compare.py [--count 20000] [--seed 1]
    python3 rust/crates/mt-naming/tools/compare.py --every-character

Needs the backend requirements. Characters unknown to the running Python are left out:
the Rust tables may be newer. Exits 1 when a difference is not covered by DIFF-033 or
DIFF-035.
"""

from __future__ import annotations

import argparse
import collections
import json
import logging
import os
import random
import re
import subprocess
import sys
import unicodedata
from pathlib import Path

REPO = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(REPO / "backend"))

from app import anime_naming as an  # noqa: E402
from app import title_match as tm  # noqa: E402

# A frozenset's order, and with it this pattern's alternation order, changes per process.
_GROUPS = sorted(tm.RELEASE_GROUP_TOKENS, key=lambda token: (-len(token), token))
tm.RELEASE_GROUP_TOKENS = dict.fromkeys(_GROUPS)

PIECES = """
S01E01 S1 E05 S02.E003 1x02 EP12 EP.7 Episode 第3集 第12话 第2季 第十季 #08 ＃9 Vol.3 vol 2 [01] [12v2] [EP03]
(1999) (2019) [2024] 1917 2001 2049 1080p 2160P 720p 4K x264 x265 H.264 h265 HEVC AVC AV1 AAC FLAC DTS-HD
DDP5.1 TrueHD7.1 10bit Ma10p_1080p WEB-DL WEBRip BluRay BDRip HDTV Baha CR NF AMZN [ANi] [VCB-Studio]
[Lilith-Raws] 【喵萌奶茶】 - VCB -TONE @FRDS -CMCTV -NTb LoliHouse CHS CHT CHS&CHT zh-CN .zh-Hans .chs .ja
.eng.srt .ass .mkv .mp4 .AVI .tar.gz tmdbid=603 [tmdbid=tv:1399] tmdb-movie-27205 {tmdb-680} TMDB: tmdb.tv.95479
[tmdbid=] [imdbid-tt0133093] tt1375666 ABP-123 SSIS_001 abc456 FC2-PPV-1234567 hhd800.com@SSNI-456 x@y CD1
Disc.2 Part 3 Pt02 Specials SP Season 3 Cour 2 葬送的芙莉莲 進撃の巨人 銀魂 が ー ｶﾞ 한국어 Ｆｕｌｌ１２ Été naïve
İstanbul ırmak ſs K Ⅳ ① ² ½ ٣ ٠٥ १२ 𝟙𝟚 😀 数字修复 内封 简繁 双语 字幕组 It it's “Quoted” ‘x’ … — – _ . , : ! ？
""".split()
CHARS = list(" .-_[](){}【】（）@#&+'\"0123456789aAzZiIsS\n\t\r\u3000\u00a0\u001c\u001f\u0085\u200b\u0301\u3099")


def seeds() -> list[str]:
    inputs = json.loads((REPO / "fixtures/golden/naming/inputs.json").read_text("utf-8"))
    names = [case["name"] for case in inputs["filename_cases"]]
    names += [text for pair in inputs["title_match_pairs"] for text in (pair["scraped"], pair["folder"])]
    names += [case["raw_title"] for case in inputs["search_query_cases"]]
    return [name for name in names if name]


def is_known(char: str) -> bool:
    return unicodedata.category(char) not in {"Cs", "Cn"}


def random_char(rng: random.Random) -> str:
    if rng.random() < 0.8:
        return rng.choice(CHARS)
    while True:
        char = chr(rng.choice([rng.randrange(0x80, 0x3000), rng.randrange(0x3000, 0x1_0000), rng.randrange(0x11_0000)]))
        if is_known(char):
            return char


def mutate(rng: random.Random, names: list[str]) -> str:
    if rng.random() < 0.25:
        parts = rng.choices(PIECES, k=rng.randint(1, 6))
        name = "".join(part + rng.choice(["", " ", ".", "_", "-", "/"]) for part in parts)
    else:
        name = rng.choice(names)
    for _ in range(rng.randint(0, 4)):
        at = rng.randint(0, len(name))
        end = min(len(name), at + rng.randint(1, 4))
        kind = rng.randrange(6)
        if kind == 0:
            name = name[:at] + name[end:]
        elif kind == 1:
            name = name[:at] + random_char(rng) + name[at:]
        elif kind == 2:
            name = name[:at] + rng.choice(["", " ", "."]) + rng.choice(PIECES) + rng.choice(["", " ", "."]) + name[at:]
        elif kind == 3:
            name = name[:at] + name[at:end].swapcase() + name[end:]
        elif kind == 4:
            name = name[:at] + name[at:end] * 2 + name[end:]
        else:
            other = rng.choice(names)
            name = name[:at] + other[rng.randint(0, len(other)) :]
    return name


# `tmdb.py` keeps this pattern inside `extract_season_episode_info`.
LOOSE_EPISODE = re.compile(
    r"\[(\d{1,4})\](?=\[[^\]]+\])|[eE][pP]?\s*(\d{1,4})|[-_. ](\d{1,4})(?:[.\-_\s]|$)"
    r"|第\s*(\d{1,4})\s*[集話话]|^(\d{1,4})[\s._-]|[#＃](\d{1,4})|[Nn]o\.?\s*(\d{1,4})"
)


def loose_episode(name: str) -> int | None:
    episode = an.extract_episode_number(name)
    if episode is None and (match := LOOSE_EPISODE.search(name)):
        episode = int(next(group for group in match.groups() if group is not None))
    return episode


def probe(name: str, other: str) -> dict:
    info = an.parse_anime_filename(name)
    token = tm.extract_tmdb_token_from_name(name)
    inferred, debug = tm.infer_tmdb_media_type({"path": "", "folder_levels": other}, [name])
    number = re.search(r"\d+", name)
    return {
        "anime": [info.clean_title, info.episode, info.episode_label, info.display_title],
        "title_key": an.normalize_title_key(name),
        "extension": an.strip_known_extension(name),
        "language_suffix": an.strip_language_suffix(name),
        "release_group": an.strip_release_group(name),
        "tags": [an.is_language_tag(name), an.is_technical_tag(name), an.is_year_token(name)],
        "loose_episode": loose_episode(name),
        "code": tm.extract_code(name),
        "code_no_clean": tm.extract_code(name, clean_jav_prefix=False),
        "jav_code": tm.extract_jav_code(name),
        "imdb": tm.extract_imdb_id_from_name(name),
        "tmdb": token and [token.id, token.media_type, token.raw, token.confidence == "explicit"],
        "remove_tmdb": tm.remove_tmdb_id_token(name),
        "clean_folder": tm.clean_folder_name(name),
        "identifier": tm.generate_folder_identifier(name),
        "scripts": [tm.extract_cjk(name), tm.extract_alpha(name), tm.extract_romaji(name)],
        "matches": tm.title_matches(name, other, tm.extract_code(other) or ""),
        "queries": tm.build_search_queries(name, [other], []),
        "specific": tm._is_specific_search_query(name),
        "season": [
            tm.is_season_folder(name),
            tm.infer_season_number(name, {}, None, other),
            int(number.group()) if number else 9999,
        ],
        "media_type": [debug["reasons"], inferred],
    }


def has_title_number(name: str) -> bool:
    """Whether DIFF-035 may apply: a bare year-like or far-future number stands in the name."""
    name = re.sub(r"(?i)\d{3,4}p", "", tm.remove_tmdb_id_token(name))
    return any(
        1888 <= int(match.group()) <= 2099 or not re.search(r"\w", name[: match.start()])
        for match in re.finditer(r"(?<![0-9A-Za-z(])\d{4}(?![0-9A-Za-z)])", name)
    )


def approved(field: str, name: str, other: str, python: object, rust: object) -> str | None:
    if field == "jav_code" and python is None and re.search(r"\s", name):
        return "DIFF-033"
    if field in {"clean_folder", "specific"} and has_title_number(name):
        return "DIFF-035"
    if has_title_number(name) or has_title_number(other):
        if field == "matches" and rust is True:
            return "DIFF-035"
        # Extra queries are allowed; every Python query must survive.
        if field == "queries" and set(python) <= set(rust):
            return "DIFF-035"
    return None


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--count", type=int, default=20_000)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--show", type=int, default=20, help="differences to print")
    parser.add_argument("--every-character", action="store_true", help="one fixed pair per character")
    target = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "rust/target"))
    parser.add_argument("--probe", type=Path, default=target / "release/examples/probe")
    args = parser.parse_args()
    logging.disable(logging.WARNING)

    rng = random.Random(args.seed)
    names = seeds()
    if args.every_character:
        chars = filter(is_known, map(chr, range(sys.maxunicode + 1)))
        cases = [[f"a{char}E05{char}1080p {char}2", f"{char}[0{char}] x264{char}-ab12{char}"] for char in chars]
    else:
        cases = [[mutate(rng, names), mutate(rng, names)] for _ in range(args.count)]
    done = subprocess.run([args.probe], input=json.dumps(cases).encode(), stdout=subprocess.PIPE, check=True)
    rust_results = json.loads(done.stdout)

    counts: collections.Counter[str] = collections.Counter()
    shown = 0
    for (name, other), rust in zip(cases, rust_results, strict=True):
        python = json.loads(json.dumps(probe(name, other)))
        assert python.keys() == rust.keys()
        for field, expected in python.items():
            if rust[field] == expected:
                continue
            reason = approved(field, name, other, expected, rust[field])
            counts[reason or f"UNAPPROVED {field}"] += 1
            if reason is None and shown < args.show:
                shown += 1
                print(f"{field}: {name!r} | {other!r}\n  python {expected!r}\n  rust   {rust[field]!r}")
    print(f"{len(cases)} name pairs, {len(cases) * len(rust_results[0])} values, differences: {dict(counts)}")
    return int(any(key.startswith("UNAPPROVED") for key in counts))


if __name__ == "__main__":
    sys.exit(main())
