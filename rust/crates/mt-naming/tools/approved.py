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

NUMBERS = ("031", "032", "033", "034", "036", "037", "038", "116")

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


INLINE_TAG = re.compile(
    r"(?i)\b(?:\d{3,4}p|4k|8k|bdrip|bluray|web-dl|webdl|webrip|hevc|avc|h\.?264|h\.?265|x264|x265|"
    rf"{INLINE_AUDIO}|10bit|8bit|12bit|ma10p)\b"
)
DASHED = re.compile(r"[\s_]+[-–—][\s_]+(\d{1,4})(\.5)?(?:v\d)?(?:-\d{1,4})?(?=$|[\s_\[(【（])")
SEASON = re.compile(
    r"(?i)[\s_]+(?:S(\d{1,2})|Season[\s_]*(\d{1,2})|(\d{1,2})(?:st|nd|rd|th)[\s_]+Season"
    r"|第\s*(\d{1,2}|[一二三四五六七八九十])\s*[季期])$"
)
_marked_episode = rewritten(
    an.extract_episode_number,
    ("stem = strip_language_suffix(strip_known_extension(name))", ""),
    ("strip_release_group(stem)", "name"),
)
an.season_in_name = lambda name: None


def bracket_bodies(text: str) -> list[str]:
    return an._BRACKET_RE.findall(text)


def dashed(stem: str) -> tuple[int, int, int | None, str] | None:
    """Start and end of the title, the season, and the number as written: `12`, `12.5`."""
    group = re.match(r"\s*[\[【]([^\]】=]{1,80})[\]】]", stem)
    is_group = bool(
        group
        and any(char.isalpha() for char in group[1])
        and not INLINE_TAG.search(group[1])
        and not an.is_technical_tag(group[1])
        and not any(map(an.is_technical_tag, bracket_bodies(group[1])))
    )
    is_tagged = INLINE_TAG.search(stem) or any(map(an.is_technical_tag, bracket_bodies(stem)))
    if not is_group and not is_tagged:
        return None
    leading = an._LEADING_GROUP_RE.match(stem)
    start = leading.end() if leading else 0
    text = stem[start:]
    if _marked_episode(re.sub(r"\b\d{3,4}x\d{3,4}\b", " ", text)) is not None:
        return None
    at_tags, at_title = [], []
    for match in DASHED.finditer(text):
        rest, value = text[match.end() :], int(match[1])
        if not any(char.isalnum() for char in text[: match.start()]) or 1888 <= value <= 2099:
            continue
        if any(map(an.is_year_token, bracket_bodies(rest))) or (value > 2099 and not is_group):
            continue
        is_last = re.match(r"(?i)[\s_]*(?:$|[\[(【（]|(?:END|FIN)\b)", rest) or INLINE_TAG.match(rest.lstrip(" _"))
        if is_last and (is_group or len(match[1]) > 1):
            at_tags.append(match)
        elif not is_last and is_group and (len(match[1]) > 1 or re.match(r"[\s_]*[-–—][\s_]", rest)):
            at_title.append(match)
    if not at_tags and not at_title:
        return None
    match = at_tags[-1] if at_tags else at_title[0]
    season = SEASON.search(text[: match.start()])
    end, number = match.start(), None
    if season:
        end, digits = season.start(), next(filter(None, season.groups()))
        number = int(digits) if digits.isdecimal() else "一二三四五六七八九十".index(digits) + 1
    return start, start + end, number, f"{int(match[1]):02d}{match[2] or ''}"


def dashed_changes() -> list[tuple]:
    """DIFF-116, on top of whatever is patched already."""
    before = {name: getattr(an, name) for name in ("strip_known_extension", "extract_episode_number")}
    title_of, parse, code_of = an.clean_anime_title, an.parse_anime_filename, tm.extract_code

    def find(name: str) -> tuple[str, tuple | None]:
        stem = an.strip_language_suffix(an.strip_known_extension(name))
        return stem, dashed(stem)

    def number(found: tuple) -> int | None:
        return int(found[3]) if found[3].isdecimal() and int(found[3]) else None

    def episode_in(stem: str) -> int | None:
        found = dashed(an.strip_language_suffix(stem))
        return number(found) if found else EPISODE_IN(stem)

    def strip_known_extension(name: str) -> str:
        stem, file_name = _strip_known_extension(name), Path(name).name
        if stem == name or not (dashed(stem) or dashed(file_name) or episode_in(file_name) != EPISODE_IN(file_name)):
            return before["strip_known_extension"](name)
        is_decimal = re.search(r"[0-9]\Z", stem) and re.match(r"\.[0-9]", file_name[len(stem) :])
        if is_decimal and (dashed(stem) or dashed(file_name)):
            return file_name
        return file_name if episode_in(stem) is None and episode_in(file_name) is not None else stem

    def extract_episode_number(name: str) -> int | None:
        _, found = find(name)
        return number(found) if found else before["extract_episode_number"](name)

    def clean_anime_title(name: str) -> str:
        stem, found = find(name)
        if not found:
            return title_of(name)
        # The title has neither a group nor an extension that could be cut off.
        same = dict.fromkeys(("strip_known_extension", "strip_language_suffix", "strip_release_group"), str.strip)
        with patched([(an, function, value) for function, value in same.items()]):
            return title_of(stem[found[0] : found[1]])

    def parse_anime_filename(name: str) -> an.AnimeNameInfo:
        _, found = find(name)
        if not found:
            return parse(name)
        title, label = an.clean_anime_title(name), f"EP{found[3]}"
        return an.AnimeNameInfo(title, number(found), label, f"{title} - {label}" if title else title)

    def season_in_name(name: str) -> int | None:
        _, found = find(name)
        return found and found[2]

    def extract_code(name: str, **options) -> str | None:
        stem = an.strip_known_extension(name)
        found = dashed(stem)
        return code_of(stem[: found[1]] if found else name, **options)

    functions = (strip_known_extension, extract_episode_number, clean_anime_title, parse_anime_filename, season_in_name)
    return [(an, function.__name__, function) for function in functions] + [(tm, "extract_code", extract_code)]


@contextlib.contextmanager
def patched(changes: list[tuple]):
    saved = [(module, name, getattr(module, name)) for module, name, _ in changes]
    for module, name, value in changes:
        setattr(module, name, value)
    try:
        yield
    finally:
        for module, name, value in saved:
            setattr(module, name, value)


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
    with patched([change for number in sorted(numbers & changes.keys()) for change in changes[number]]):
        with patched(dashed_changes() if "116" in numbers else []):
            yield
