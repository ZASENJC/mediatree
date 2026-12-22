#!/usr/bin/env python3
"""List golden files that no Rust source names.

A recorded behaviour nobody compares against proves nothing. A file counts as
read when one crate names both its group and the file itself, with or without the
extension and prefix. Tests that load a whole directory are not recognised, so
check a listed file before calling it unread.

Usage: unread_golden.py [GROUP ...]    e.g. unread_golden.py scan tmdb
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
STRING = re.compile(r'"([^"\\\n]{1,200})"')


def crates() -> list[tuple[set[str], str]]:
    """The last path part of every string in each crate, and all its strings joined."""
    found = []
    for manifest in (ROOT / "rust").rglob("Cargo.toml"):
        if "target" in manifest.parts:
            continue
        strings = []
        for folder in ("src", "tests", "examples"):
            for source in (manifest.parent / folder).rglob("*.rs"):
                strings += STRING.findall(source.read_text(encoding="utf-8"))
        found.append(({text.rsplit("/", 1)[-1] for text in strings}, "\n".join(strings)))
    return found


def main() -> int:
    wanted = set(sys.argv[1:])
    sources = crates()
    unread = 0
    for path in sorted((ROOT / "fixtures/golden").glob("*/*")):
        group = path.parent.name
        if not path.is_file() or path.suffix in {".md", ".db"} or (wanted and group not in wanted):
            continue
        stem = path.stem
        short = stem.split(".", 1)[-1]
        spellings = {path.name, stem, short, f"{short}{path.suffix}"}
        if not any(group in text and spellings & names for names, text in sources):
            print(f"{group}/{path.name}")
            unread += 1
    print(f"{unread} not named in any Rust source")
    return 0


if __name__ == "__main__":
    sys.exit(main())
