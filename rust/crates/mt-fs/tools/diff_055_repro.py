#!/usr/bin/env python3.11
"""Reproduce DIFF-055 against the frozen Python, so the Rust defence has a control.

Task card C7's acceptance asks for the symlink-escape case "实测". A test that only
asserts "Rust refused the archive" proves nothing on its own - the archive might
simply be malformed. So this script builds the exact archive from
`09-diff-registry.md` DIFF-055 and runs it through:

  1. `updater._safe_extract_tar` as it exists in `backend/app` (frozen), and
  2. `_safe_extract_tar` hardened the way DIFF-055 prescribes (also validating
     `linkname` + `filter="data"`).

The first must write a file outside the target; the second must land zero files.
`rust/crates/mt-fs/tests/diff_055_symlink.rs` builds the same archive in Rust and
asserts the same "zero files outside" outcome, so the two implementations are
compared against one fixture shape rather than against prose.

Run from the repository root:

    python3.11 -I rust/crates/mt-fs/tools/diff_055_repro.py

Exit code 0 = the frozen Python is vulnerable AND the hardened version is not.
"""

import importlib.util
import io
import json
import os
import pathlib
import sys
import tarfile
import tempfile

# <repo>/rust/crates/mt-fs/tools/diff_055_repro.py -> parents[4] is <repo>.
REPO = pathlib.Path(__file__).resolve().parents[4]


def load_updater_safe_extract():
    """Import `_safe_extract_tar` from the frozen Python without its dependencies.

    `updater.py` imports FastAPI, httpx and the settings object at module scope, so a
    plain import needs the whole backend environment. The function itself only uses
    `tarfile` and `pathlib`, so it is extracted from the source with `ast` and
    compiled standalone - which also guarantees the code under test is the code in
    the repository, not a copy.
    """
    import ast
    import textwrap

    source_path = REPO / "backend/app/updater.py"
    source = source_path.read_text(encoding="utf-8")
    tree = ast.parse(source)
    for node in tree.body:
        if isinstance(node, ast.FunctionDef) and node.name == "_safe_extract_tar":
            module = ast.Module(body=[node], type_ignores=[])
            namespace: dict = {"tarfile": tarfile, "Path": pathlib.Path}
            exec(compile(module, str(source_path), "exec"), namespace)  # noqa: S102
            return namespace["_safe_extract_tar"]
    raise SystemExit("could not find _safe_extract_tar in backend/app/updater.py")


def hardened_safe_extract(tar_path: pathlib.Path, target: pathlib.Path) -> None:
    """DIFF-055's prescribed fix: check name AND linkname, then extract with filter."""
    target_root = target.resolve()
    with tarfile.open(tar_path, "r:gz") as tar:
        for member in tar.getmembers():
            member_path = (target / member.name).resolve()
            try:
                member_path.relative_to(target_root)
            except ValueError as exc:
                raise ValueError(
                    f"Archive member escapes target directory: {member.name}"
                ) from exc
            # The step the original implementation was missing.
            if member.issym() or member.islnk():
                link_path = (target / member.linkname).resolve()
                if not link_path.is_relative_to(target_root):
                    raise ValueError(
                        f"Archive link target escapes: {member.name} -> {member.linkname}"
                    )
        # Python 3.12+'s official hardening; also rejects absolute paths, links and
        # device files even if the checks above were bypassed.
        tar.extractall(target, filter="data")


def build_archive(path: pathlib.Path, outside: pathlib.Path) -> pathlib.Path:
    """The DIFF-055 archive: a symlink out, then a member written through it."""
    archive = path / "malicious.tar.gz"
    with tarfile.open(archive, "w:gz") as tar:
        link = tarfile.TarInfo("link")
        link.type = tarfile.SYMTYPE
        link.linkname = str(outside)
        tar.addfile(link)

        payload = b"ESCAPED!"
        member = tarfile.TarInfo("link/escaped.txt")
        member.size = len(payload)
        tar.addfile(member, io.BytesIO(payload))
    return archive


def run(case, archive: pathlib.Path, workdir: pathlib.Path) -> dict:
    target = workdir / "target"
    target.mkdir()
    # `outside` already exists (it is the symlink's destination, created before the
    # archive was built), so this only asserts the invariant.
    outside = workdir / "outside"
    assert outside.is_dir(), "the escape destination must exist before extraction"

    try:
        case(archive, target)
        outcome = "extracted"
    except Exception as error:  # noqa: BLE001 - the point is to record the failure
        outcome = f"{type(error).__name__}: {error}"

    escaped = outside / "escaped.txt"
    return {
        "outcome": outcome,
        "wrote_outside_target": escaped.exists(),
        "escaped_contents": escaped.read_text() if escaped.exists() else None,
        "files_landed_inside": sorted(
            str(p.relative_to(target)) for p in target.rglob("*")
        ),
    }


def main() -> int:
    frozen = load_updater_safe_extract()

    results: dict[str, dict] = {}
    for label, case in [
        ("frozen_python", frozen),
        ("hardened_python", hardened_safe_extract),
    ]:
        with tempfile.TemporaryDirectory() as tmp:
            workdir = pathlib.Path(tmp)
            outside = workdir / "outside"
            outside.mkdir()
            archive = build_archive(workdir, outside)
            results[label] = run(case, archive, workdir)

    print(json.dumps(results, indent=2, ensure_ascii=False))

    frozen_escaped = results["frozen_python"]["wrote_outside_target"]
    hardened_escaped = results["hardened_python"]["wrote_outside_target"]

    print()
    print(f"frozen  _safe_extract_tar wrote outside target: {frozen_escaped}")
    print(f"hardened version wrote outside target:          {hardened_escaped}")
    print(f"hardened files landed inside target:            {results['hardened_python']['files_landed_inside']}")

    if not frozen_escaped:
        print("UNEXPECTED: the frozen code was expected to be vulnerable (DIFF-055)")
        return 1
    if hardened_escaped:
        print("UNEXPECTED: the hardened version still escapes")
        return 1
    print()
    print("OK: DIFF-055 reproduces on the frozen code and the documented fix stops it.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
