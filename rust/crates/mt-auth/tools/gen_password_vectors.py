#!/usr/bin/env python3.11
"""Generate mt-auth's Python-produced fixtures (task card C7).

The auth golden file `fixtures/golden/auth_gateway/auth_gateway.tokens.json`
(B8) already pins token *verification* vectors. It does not contain the literal
hashes for the password cases - `auth_gateway.passwords.json` records
`valid`/`upgraded` only, because the salt was random for those rows. So this
script issues the missing literals with the fixed salt B8 used
(`PBKDF2_SALT = bytes.fromhex("b8"*16)`) and writes them next to the crate.

Run from the repository root:

    python3.11 -I rust/crates/mt-auth/tools/gen_password_vectors.py

The output is deterministic: re-running it produces a byte-identical file, so a
reviewer can recompute it. `tests/python_vectors.rs` asserts the file is current
by re-deriving every value with the Rust implementation.

Why Python and not Rust: the point of the file is to prove *cross-language*
compatibility. Generating it with the crate under test would make the test
circular.
"""

import hashlib
import json
import pathlib

# B8's fixed salt (specs/auth-gateway.md section 15.1).
SALT = bytes.fromhex("b8" * 16)
ITERATIONS = 100_000

OUT = pathlib.Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "python_vectors.json"


def pbkdf2(password: str) -> str:
    key = hashlib.pbkdf2_hmac("sha256", password.encode(), SALT, ITERATIONS)
    return f"pbkdf2:{SALT.hex()}:{key.hex()}"


def legacy(password: str) -> str:
    return hashlib.sha256(password.encode()).hexdigest()


def main() -> None:
    pbkdf2_hash = pbkdf2("C7Passw0rd")

    vectors = {
        "meta": {
            "generator": "rust/crates/mt-auth/tools/gen_password_vectors.py",
            "python": "3.11",
            "salt_hex": SALT.hex(),
            "iterations": ITERATIONS,
            "note": (
                "Every hash literal below was produced by CPython "
                "(hashlib.pbkdf2_hmac / hashlib.sha256). The Rust side must "
                "verify each one and MUST NOT upgrade the rows marked "
                "upgrade=false."
            ),
        },
        # ---- verification matrix -------------------------------------------
        "verify": [
            {
                "label": "pbkdf2 correct",
                "password": "C7Passw0rd",
                "stored": pbkdf2_hash,
                "valid": True,
                "upgraded": False,
            },
            {
                "label": "pbkdf2 wrong",
                "password": "C7Passw0rd!",
                "stored": pbkdf2_hash,
                "valid": False,
                "upgraded": False,
            },
            {
                "label": "pbkdf2 empty password",
                "password": "",
                "stored": pbkdf2_hash,
                "valid": False,
                "upgraded": False,
            },
            {
                # `database.py:744-745`: an empty stored hash accepts anything.
                "label": "empty stored hash accepts any password",
                "password": "literally anything",
                "stored": "",
                "valid": True,
                "upgraded": False,
            },
            {
                "label": "legacy sha256 correct upgrades",
                "password": "legacypass",
                "stored": legacy("legacypass"),
                "valid": True,
                "upgraded": True,
            },
            {
                "label": "legacy sha256 wrong",
                "password": "wrong",
                "stored": legacy("legacypass"),
                "valid": False,
                "upgraded": False,
            },
            {
                # hexdigest() is lowercase, so an uppercase digest is a different
                # string and never matches (and therefore never upgrades).
                "label": "legacy sha256 uppercase never matches",
                "password": "legacypass",
                "stored": legacy("legacypass").upper(),
                "valid": False,
                "upgraded": False,
            },
            {
                # `pbkdf2:` + two parts reaches `bytes.fromhex`, which raises
                # ValueError, caught -> (False, None). No fall-through here
                # because the length check passed.
                "label": "pbkdf2 non-hex salt",
                "password": "x",
                "stored": "pbkdf2:zzzz:" + "aa" * 32,
                "valid": False,
                "upgraded": False,
            },
            {
                # Only one colon after the prefix, so `len(parts) == 2`, the
                # length check fails, and Python FALLS THROUGH to the legacy
                # comparison - which cannot match either. Still false, but via a
                # different branch.
                "label": "pbkdf2 only two parts falls through to legacy",
                "password": "x",
                "stored": "pbkdf2:deadbeef",
                "valid": False,
                "upgraded": False,
            },
            {
                "label": "pbkdf2 empty key hex",
                "password": "x",
                "stored": "pbkdf2:" + SALT.hex() + ":",
                "valid": False,
                "upgraded": False,
            },
        ],
        # ---- issuance -------------------------------------------------------
        # A hash the Rust side must be able to *produce* byte-for-byte given the
        # same salt, so a Rust-written config.json is readable by the Python
        # image after a rollback.
        "issue": [
            {
                "password": "C7Passw0rd",
                "salt_hex": SALT.hex(),
                "hash": pbkdf2_hash,
            },
            {
                "password": "another-password",
                "salt_hex": SALT.hex(),
                "hash": pbkdf2("another-password"),
            },
        ],
        # ---- bytes.fromhex acceptance (feeds the hash parser) ---------------
        "fromhex": [
            {"input": SALT.hex(), "hex": SALT.hex()},
            {"input": SALT.hex().upper(), "hex": SALT.hex()},
            {"input": "b8b8 b8b8", "hex": "b8b8b8b8"},
            {"input": " b8b8 ", "hex": "b8b8"},
            {"input": "b8\nb8b8", "hex": "b8b8b8"},
            {"input": "  ", "hex": ""},
            {"input": "", "hex": ""},
        ],
        "fromhex_rejected": ["b8b", "b8 b", "zz", "b8\u00a0b8", "b8\u2003b8"],
    }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(vectors, indent=2, ensure_ascii=False, sort_keys=False) + "\n",
        encoding="utf-8",
    )
    print(f"wrote {OUT} ({OUT.stat().st_size} bytes)")
    print("sha256:", hashlib.sha256(OUT.read_bytes()).hexdigest())


if __name__ == "__main__":
    main()
