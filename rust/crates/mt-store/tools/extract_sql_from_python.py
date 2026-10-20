#!/usr/bin/env python3.11
"""Extract the migration SQL from the frozen Python source into Rust constants.

`backend/app/db/migrations.py:init_schema()` must be ported statement by
statement (D1). Hand-transcribing 36 ALTER statements plus a 155-line
`executescript` block invites silent drift, so this tool reads the Python
source with `ast` (no imports, no execution of the backend) and emits the Rust
constants that live between the generated markers in
`rust/crates/mt-store/src/migrate.rs`.

Usage (from the crate root, or anywhere with `--root`):

    python3.11 tools/extract_sql_from_python.py --check     # CI / pre-commit
    python3.11 tools/extract_sql_from_python.py --write     # regenerate
    python3.11 tools/extract_sql_from_python.py --print     # stdout only

Exit codes: 0 = in sync (or written), 1 = drift, 2 = cannot read inputs.

The tool is intentionally dependency-free: it runs with `python3.11 -I`.
"""

from __future__ import annotations

import argparse
import ast
import pathlib
import sys

BEGIN_MARKER = "// BEGIN GENERATED: from backend/app/db/migrations.py by tools/extract_sql_from_python.py"
END_MARKER = "// END GENERATED"

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"

ALTARS_VAR = "MOVIES_COLUMN_ALTERS"
TAGS_VAR = "TAGS_COLUMNS_MIGRATION"
SCRIPT_VAR = "SCHEMA_SCRIPT"
SCRIPT_REF_VAR = "SCHEMA_SCRIPT_REF"


class ExtractionError(RuntimeError):
    pass


def find_root(start: pathlib.Path) -> pathlib.Path:
    """Walk upwards until the frozen Python source is found."""
    for candidate in (start, *start.parents):
        if (candidate / "backend" / "app" / "db" / "migrations.py").is_file():
            return candidate
    raise ExtractionError(f"cannot find backend/app/db/migrations.py above {start}")


def read_source(root: pathlib.Path) -> pathlib.Path:
    path = root / "backend" / "app" / "db" / "migrations.py"
    if not path.is_file():
        raise ExtractionError(f"cannot find frozen Python source: {path}")
    return path


def extract(path: pathlib.Path) -> dict:
    """Return {'alters': [str], 'tags': [str], 'script': str, 'script_ref': str}."""
    source = path.read_text(encoding="utf-8")
    tree = ast.parse(source, filename=str(path))

    init_schema = None
    for node in ast.walk(tree):
        if isinstance(node, ast.AsyncFunctionDef) and node.name == "init_schema":
            init_schema = node
            break
    if init_schema is None:
        raise ExtractionError("init_schema() not found in migrations.py")

    alters = None
    script = None
    tags_statements: list[str] = []
    for node in ast.walk(init_schema):
        # migrations = [ ... ]
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            target = node.targets[0]
            if isinstance(target, ast.Name) and target.id == "migrations":
                alterations = ast.literal_eval(node.value)
                if not isinstance(alterations, list) or not all(
                    isinstance(item, str) for item in alterations
                ):
                    raise ExtractionError("migrations is not a list of string literals")
                alters = alterations
        # await db.executescript("""...""")
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
            if node.func.attr == "executescript":
                script = ast.literal_eval(node.args[0])
        # await db.execute("literal") -- the tags migration is the only place
        # that passes a literal to execute(); the ALTER loop passes `mig`.
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
            if node.func.attr == "execute" and node.args:
                first = node.args[0]
                if isinstance(first, ast.Constant) and isinstance(first.value, str):
                    tags_statements.append(first.value)

    # ast.walk() is breadth-first, so restore source order for the two tags
    # statements (they are the only literal db.execute() calls anyway).
    tags_statements.sort(key=lambda item: source.index(item))

    if alters is None:
        raise ExtractionError("migrations list not found")
    if script is None:
        raise ExtractionError("executescript() block not found")
    if len(tags_statements) != 2:
        raise ExtractionError(
            f"expected 2 literal db.execute() statements (tags migration), got {len(tags_statements)}"
        )

    return {
        "alters": alters,
        "tags": tags_statements,
        "script": script,
        "script_ref": "schema script (CREATE TABLE/INDEX IF NOT EXISTS)",
    }


def rust_string(value: str) -> str:
    escaped = value.replace("\\", "\\\\").replace('"', '\\"')
    if any(ord(ch) < 0x20 and ch not in "\n" for ch in value):
        escaped = "".join(
            ch if (ch == "\n" or ord(ch) >= 0x20) else "\\u{%x}" % ord(ch) for ch in escaped
        )
    return f'"{escaped}"'


def render(payload: dict) -> str:
    lines: list[str] = []
    lines.append(BEGIN_MARKER)
    lines.append(f"// Baseline commit: {BASELINE_COMMIT}")
    lines.append(f"// Statement count: {len(payload['alters'])} ALTERs, {len(payload['tags'])} tags statements")
    lines.append("")
    lines.append("/// `migrations.py:21-58` — one entry per `ALTER TABLE`, in source order.")
    lines.append("///")
    lines.append("/// Every statement is executed as-is; failures that match")
    lines.append("/// [`is_expected_migration_error`] are tolerated exactly like Python's")
    lines.append("/// `except Exception` block.")
    lines.append(f"pub const {ALTARS_VAR}: &[&str] = &[")
    for statement in payload["alters"]:
        lines.append(f"    {rust_string(statement)},")
    lines.append("];")
    lines.append("")
    lines.append("/// `migrations.py:69-70` — the pair guarded by a single `try` block.")
    lines.append("///")
    lines.append("/// Python semantics (read them carefully, the port depends on it): when the")
    lines.append("/// `ALTER` fails, the `UPDATE` backfill is **not** attempted, because both")
    lines.append("/// statements share one `try`. A database that already has the column")
    lines.append("/// therefore keeps its NULL `created_at` values forever.")
    lines.append(f"pub const {TAGS_VAR}: &[&str] = &[")
    for statement in payload["tags"]:
        lines.append(f"    {rust_string(statement)},")
    lines.append("];")
    lines.append("")
    lines.append("/// `migrations.py:77-232` — the `executescript` payload, byte for byte.")
    lines.append("///")
    lines.append("/// The text is preserved verbatim (including indentation) because SQLite")
    lines.append("/// stores the original statement text in `sqlite_master`, and D1 requires the")
    lines.append("/// exported schema to be byte-identical to Python's.")
    script = payload["script"]
    if '"#' in script:
        raise ExtractionError('script contains the raw-string terminator `"#`')
    lines.append(f"pub const {SCRIPT_VAR}: &str = r#\"{script}\"#;")
    lines.append("")
    lines.append("/// Human-readable label used in error reports for the script step.")
    lines.append(f"pub const {SCRIPT_REF_VAR}: &str = {rust_string(payload['script_ref'])};")
    lines.append(END_MARKER)
    return "\n".join(lines) + "\n"


def replace_generated(rust_path: pathlib.Path, block: str) -> str:
    if not rust_path.is_file():
        raise ExtractionError(f"cannot find {rust_path}")
    text = rust_path.read_text(encoding="utf-8")
    start = text.find(BEGIN_MARKER)
    end = text.find(END_MARKER)
    if start < 0 or end < 0 or end < start:
        raise ExtractionError(f"generated markers not found in {rust_path}")
    end_line = text.index("\n", end) + 1
    return text[:start] + block + text[end_line:]


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=None,
        help="repository root (default: nearest ancestor containing backend/app/db/migrations.py)",
    )
    parser.add_argument("--write", action="store_true", help="rewrite src/migrate.rs")
    parser.add_argument("--check", action="store_true", help="fail when src/migrate.rs is stale")
    parser.add_argument("--print", dest="print_only", action="store_true", help="print the block")
    args = parser.parse_args(argv)

    root: pathlib.Path = args.root if args.root is not None else find_root(
        pathlib.Path(__file__).resolve().parent
    )
    root = root.resolve()
    source = read_source(root)
    payload = extract(source)
    block = render(payload)

    if args.print_only:
        sys.stdout.write(block)
        return 0

    rust_path = root / "rust" / "crates" / "mt-store" / "src" / "migrate.rs"
    if args.write:
        updated = replace_generated(rust_path, block)
        rust_path.write_text(updated, encoding="utf-8")
        print(f"wrote generated block into {rust_path}")
        print(f"  alters: {len(payload['alters'])}  tags statements: {len(payload['tags'])}  script bytes: {len(payload['script'])}")
        return 0

    if args.check:
        current = replace_generated(rust_path, block)
        on_disk = rust_path.read_text(encoding="utf-8")
        if current != on_disk:
            print("DRIFT: src/migrate.rs generated block does not match the Python source")
            print(f"run: python3.11 tools/extract_sql_from_python.py --write   (root={root})")
            return 1
        print(f"OK: Rust SQL constants match {source.relative_to(root)}")
        print(f"  alters: {len(payload['alters'])}  tags statements: {len(payload['tags'])}  script bytes: {len(payload['script'])}")
        return 0

    parser.print_help()
    return 2


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except ExtractionError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        sys.exit(2)
