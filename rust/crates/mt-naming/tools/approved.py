"""The approved naming changes, written a second time in Python for `compare.py`.

`applied({"031", ...})` patches the frozen modules for a while. DIFF-035 is missing: its rule
is too long to write twice, so `compare.py` only checks when it may apply.
"""

from __future__ import annotations

import contextlib
import inspect
import re
from pathlib import Path

from app import anime_naming as an
from app import title_match as tm

NUMBERS = ("031", "032", "033", "034", "036", "037", "038")

AUDIO = r"(?:(?:aac|flac|opus|ddp|eac3|ac3|dts(?:hd(?:ma|hra)?|x)?|truehd)(?:10|2[01]|[567]1)?(?:atmos)?)"
INLINE_AUDIO = (
    r"(?:aac|flac|opus|ddp|eac3|ac3|dts(?:[\s.-]?hd(?:[\s._-]?(?:ma|hra))?|[\s-]?x)?|truehd)"
    r"(?:[\s._-]?(?:1[._]0|2[._][01]|[567][._]1))?(?:[\s._-]?atmos)?"
)
NUMBERED = r"(?:\[\s*\d{1,4}\s*\]){2,}"
_is_technical_tag = an.is_technical_tag
_strip_known_extension = an.strip_known_extension
_clean_folder_name = tm.clean_folder_name
_extract_code_raw = tm._extract_code_raw


def rewritten(function, *changes: tuple[str, str]):
    source = inspect.getsource(function)
    for old, new in changes:
        assert old in source, old
        source = source.replace(old, new)
    scope: dict = {}
    exec(compile(source, function.__name__, "exec"), function.__globals__, scope)  # noqa: S102
    return scope[function.__name__]


EPISODE_IN = rewritten(
    an.extract_episode_number, ("strip_language_suffix(strip_known_extension(name))", "strip_language_suffix(name)")
)
CLEAN_ANIME_TITLE = rewritten(an.clean_anime_title, ('aac|flac|opus|ddp|eac3|ac3|dts|"', f'" r"{INLINE_AUDIO}|"'))


def is_encoder(word: str) -> bool:
    if re.fullmatch(r"(?i)[0-9]+p", word):
        return int(word[:-1]) in {240, 360, 480, 540, 576, 720, 1080, 1440, 2160, 4320}
    return bool(re.search(r"[0-9]", word)) and an.is_technical_tag(word)


def extract_code_raw(name: str) -> str | None:
    name = re.sub(r"(?i)(?<![A-Z0-9])[HX][-_]26[45](?![A-Z0-9])", " ", name)
    words = re.split(r"([A-Za-z0-9]+)", name)
    name = "".join(" " if is_encoder(word) else word for word in words)
    return _extract_code_raw(name)


def is_technical_tag(value: str) -> bool:
    compact = an._compact_tag((value or "").strip())
    combined = rf"(?:x26[45]|hevc|avc|av1|h26[45]){AUDIO}{{0,3}}|{AUDIO}{{1,3}}"
    return _is_technical_tag(value) or bool(re.fullmatch(combined, compact))


def explicit_jav_code_raw(name: str) -> str | None:
    match = tm.JAV_EXPLICIT_CODE_PATTERN.search(name)
    if match is None or name[: match.start()][-1:].isspace():
        match = tm.JAV_EXPLICIT_COMPACT_CODE_PATTERN.search(name)
    return match and tm._format_code_match(match)


def remove_tmdb_id_token(name: str) -> str:
    text = tm.LEADING_BRACKET_GROUP_PATTERN.sub(" ", name or "")
    for pattern in (tm.TMDB_BRACKET_PATTERN, tm.TMDB_TYPED_PATTERN, tm.TMDB_ID_PATTERN, tm.TMDB_MALFORMED_PATTERN):
        text = pattern.sub(" ", text)
    text = re.sub(r"[\[\(\{]\s*[\]\)\}]", " ", text)
    text = re.sub(r"^\s*[-_]\s*", " ", re.sub(r"\s*[-_]\s*$", " ", text))
    if not re.match(r"[\s\-_]*\(\d{4}\)", text):
        text = re.sub(r"^[\s\-_\[\](){}]+", "", text)
    # Brackets without a partner go, all others stay.
    marks = list(text)
    pairs = {"]": "[", ")": "(", "}": "{"}
    opened: list[int] = []
    for at, char in enumerate(text):
        if char in pairs.values():
            opened.append(at)
        elif pairs.get(char) in [text[index] for index in opened]:
            while text[last := opened.pop()] != pairs[char]:
                marks[last] = " "
        elif char in pairs:
            marks[at] = " "
    for at in opened:
        marks[at] = " "
    return re.sub(r"\s+", " ", "".join(marks)).strip(" -_")


def strip_known_extension(name: str) -> str:
    stem, file_name = _strip_known_extension(name), Path(name).name
    if stem != name and EPISODE_IN(stem) is None and EPISODE_IN(file_name) is not None:
        return file_name
    return stem


def clean_folder_name(name: str) -> str:
    return _clean_folder_name(re.sub(NUMBERED, " ", name))


@contextlib.contextmanager
def applied(numbers: set[str]):
    changes = {
        "031": [(tm, "_extract_code_raw", extract_code_raw)],
        "032": [
            (an, "is_technical_tag", is_technical_tag),
            (an, "clean_anime_title", CLEAN_ANIME_TITLE),
        ],
        "033": [(tm, "_extract_explicit_jav_code_raw", explicit_jav_code_raw)],
        "034": [(tm, "remove_tmdb_id_token", remove_tmdb_id_token)],
        "036": [
            (tm, "EPISODE_HINT_PATTERN", re.compile(f"{NUMBERED}|{tm.EPISODE_HINT_PATTERN.pattern[4:]}", re.IGNORECASE)),
            (tm, "clean_folder_name", clean_folder_name),
        ],
        "037": [
            (
                tm,
                "TMDB_MALFORMED_PATTERN",
                re.compile(tm.TMDB_MALFORMED_PATTERN.pattern.replace("(?:id)?", "(?:id|[:=._-])")),
            )
        ],
        "038": [(an, "strip_known_extension", strip_known_extension)],
    }
    saved = []
    try:
        for number in sorted(numbers):
            for module, name, value in changes[number]:
                saved.append((module, name, getattr(module, name)))
                setattr(module, name, value)
        yield
    finally:
        for module, name, value in reversed(saved):
            setattr(module, name, value)
