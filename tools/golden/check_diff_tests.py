#!/usr/bin/env python3
"""Lists approved differences that no Rust or frontend test names.

Golden data records what Python did, so a change that was approved but never made still
passes every golden test. Each DIFF therefore needs a test that names it (`DIFF-031`).

usage: check_diff_tests.py [extra worktree ...]
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
REGISTRY = ROOT / "docs/rust-refactor/09-diff-registry.md"
SKIPPED = {"node_modules", "target", "dist"}


def test_files(tree):
    for folder, pattern in (("rust", "*.rs"), ("frontend", "*.test.ts*")):
        for path in (tree / folder).rglob(pattern):
            if SKIPPED.isdisjoint(path.relative_to(tree).parts):
                yield path


def named_in_tests(tree):
    for path in test_files(tree):
        text = path.read_text(encoding="utf-8")
        in_test_file = "tests" in path.parts or path.name in {"tests.rs"} or ".test." in path.name
        if not in_test_file:
            _, marker, text = text.partition("#[cfg(test)]")
            if not marker:
                continue
        yield from re.findall(r"DIFF-(\d{3})", text)


def main():
    registered = {}
    for line in REGISTRY.read_text(encoding="utf-8").splitlines():
        if match := re.match(r"\| DIFF-(\d{3}) \| (.*?) \|", line):
            registered[match[1]] = match[2]
    trees = [ROOT, *map(Path, sys.argv[1:])]
    named = {number for tree in trees for number in named_in_tests(tree)}
    missing = sorted(set(registered) - named)
    for number in missing:
        print(f"DIFF-{number}  {registered[number]}")
    print(f"{len(registered)} registered, {len(missing)} not named in any test")
    return 1 if missing else 0


if __name__ == "__main__":
    sys.exit(main())
