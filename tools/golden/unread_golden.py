#!/usr/bin/env python3
"""List golden files that no Rust source names.

A recorded behaviour nobody compares against proves nothing. A file counts as
read when its name, or its name without the extension or the group prefix,
appears as a string in a Rust source. Tests that load a whole directory are not
recognised, so check a listed file before calling it unread.

Usage: unread_golden.py [GROUP ...]    e.g. unread_golden.py scan tmdb
"""

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
STRING = re.compile(r'"([^"\\\n]{1,200})"')


def named_in_rust() -> set[str]:
    names = set()
    for source in (ROOT / "rust").rglob("*.rs"):
        if "target" in source.parts:
            continue
        for text in STRING.findall(source.read_text(encoding="utf-8")):
            names.add(text.rsplit("/", 1)[-1])
    return names


def main() -> int:
    wanted = set(sys.argv[1:])
    names = named_in_rust()
    unread = 0
    for path in sorted((ROOT / "fixtures/golden").glob("*/*")):
        group = path.parent.name
        if not path.is_file() or path.suffix in {".md", ".db"} or (wanted and group not in wanted):
            continue
        stem = path.stem
        short = stem.split(".", 1)[-1]
        if names.isdisjoint({path.name, stem, short, f"{short}{path.suffix}"}):
            print(f"{group}/{path.name}")
            unread += 1
    print(f"{unread} not named in any Rust source")
    return 0


if __name__ == "__main__":
    sys.exit(main())
