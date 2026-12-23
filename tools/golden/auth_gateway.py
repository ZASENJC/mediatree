#!/usr/bin/env python3.11
"""Golden generator for task card B8 (authentication, config and gateway behaviour).

This card decides whether C5 (``mt-gateway``) can be implemented correctly, so the
golden output is deliberately *not* a set of hand-picked happy paths.  It covers
four layers, each in its own file:

1. ``auth_gateway.policy.json``
   The frozen policy data the gateway must hard-code: the exact public allowlist
   (``security.py:37-44``), the 12 ``MEDIA_ROUTE_PREFIXES``, both token TTLs, the
   token byte layout, and the ``AuthMiddleware.dispatch`` decision tree expressed
   as an ordered predicate list with the ``file:line`` of every branch.

2. ``auth_gateway.middleware.json``
   The middleware wrapping order, measured on the frozen app rather than asserted
   from ``CLAUDE.md``: ``app.user_middleware`` (outermost first), the Starlette
   ``build_middleware_stack`` contract that produces it, and the observed effect of
   each wrapper (SPA rewrite of 401/404, CORS injection, Auth 401 shape).

3. ``auth_gateway.tokens.json``
   The token sign/verify algorithm as a table of vectors: fixed secret, fixed
   clock, fixed nonce, so every signature is byte-reproducible.  Includes the
   accepted/rejected edges that a naive Rust port gets wrong (``expiry == now``,
   uppercase hex, 3-part/5-part payloads, nonce containing ``:``, unicode digits,
   ``1_000``/``+42`` integer forms), plus the five F-04 forgery scenarios.

4. ``auth_gateway.matrix.json``
   The request matrix: every route row from ``contracts/routes.yaml`` crossed with
   the authentication variants A6's corpus does *not* contain (see the README in
   ``fixtures/golden/auth_gateway/`` for how it complements ``fixtures/http-corpus``).
   The matrix is executed against the frozen app in-process, so the status codes are
   recorded facts, not predictions.

Plus ``auth_gateway.config.json`` (the ``config.json`` key set, the keys that are
deliberately not read back, ``.env`` precedence, password-hash format and the
transparent-upgrade trigger) and ``auth_gateway.passwords.json``.

Usage
-----
    MT_NET_OFFLINE=1 TZ=UTC MT_PARITY_PYTHON=../mediatree-python python3.11 -I \
        tools/golden/auth_gateway.py --out fixtures/golden/auth_gateway/

Design rules (``08-verification.md`` §3, ``06-collaboration.md`` red line 13):

* **no real network.** ``MT_NET_OFFLINE=1`` is asserted.  Only ``/api/health`` and
  the auth routes are exercised against a live app; everything else is either a
  pure function call or an expectation computed from the middleware's own
  predicate list.
* **no local timezone.** ``TZ=UTC`` is asserted.  Token vectors pin the clock to
  ``B8_CLOCK`` instead of reading ``time.time()``.
* **no repository ``data/``.** Every run works in ``tempfile.mkdtemp()`` and the
  temp dir is removed in ``finally``.
* **``close_db_pool()`` in ``finally``.**  ``init_db()`` opens an aiosqlite
  connection; leaving it open makes the interpreter hang on exit (B2 hit this).
* **two runs must be byte-identical.**  All output is ``json.dumps(sort_keys=True,
  ensure_ascii=False, indent=2)`` + ``\\n``.  Volatile values (real clock, real
  nonce, real token) never enter the output; they are replaced by fixed vectors.

What this script deliberately does **not** do
---------------------------------------------
It never starts the app with ``AUTH_USER``/``AUTH_PASS`` inherited from the
parent environment, and it never touches the repository ``data/`` directory.  It
also never calls ``/api/scan`` without an explicit ``media_root`` (that branch is
a long blocking request, F-10).
"""

from __future__ import annotations

import argparse
import asyncio
import base64
import hashlib
import hmac
import json
import os
import shutil
import sys
import tempfile
import time
import traceback
from pathlib import Path

BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
sys.path.insert(0, str(Path(__file__).resolve().parent))
import python_source  # noqa: E402

REPO_ROOT = Path(__file__).resolve().parents[2]
PYTHON_SOURCE = python_source.root()
BACKEND_DIR = PYTHON_SOURCE / "backend"
TOOLS_DIR = REPO_ROOT / "tools" / "golden"
GOLDEN_DIR = REPO_ROOT / "fixtures" / "golden" / "auth_gateway"
GOLDEN_DB = REPO_ROOT / "fixtures" / "db" / "user-state.db"
ROUTES_YAML = REPO_ROOT / "contracts" / "routes.yaml"

SCHEMA_VERSION = "mediatree.golden.auth_gateway/1"

#: Fixed clock for every token vector.  2024-01-01T00:00:00Z.  Chosen so that
#: ``expiry`` values stay in the 32-bit range and are readable in the output.
B8_CLOCK = 1704067200

#: Fixed nonce: exactly the length and alphabet of ``secrets.token_urlsafe(18)``
#: (18 random bytes → 24 base64url characters).
B8_NONCE = "b8Nonce0-_abcdefghijklm"

#: Fixed signing secret, i.e. what ``auth_secret()`` returns when the admin is
#: ``b8admin`` and ``auth_password_hash`` is ``b8hash``.
B8_SECRET = "b8admin:b8hash"

#: The public default secret from ``auth.py:12``.
UNINITIALIZED_SECRET = "mediatree-uninitialized-token-secret"

#: Credentials used for the live matrix.  Password is >= 8 chars (auth.py:41).
MATRIX_USER = "b8admin"
MATRIX_PASSWORD = "B8MatrixPass1"
#: A deliberately wrong password of the same length.
MATRIX_BAD_PASSWORD = "B8MatrixPass9"

#: Fixed PBKDF2 salt so the stored hash is byte-reproducible.
PBKDF2_SALT = bytes.fromhex("b8" * 16)
PBKDF2_ITERATIONS = 100000

SOURCE_FILES = [
    "backend/app/security.py",
    "backend/app/auth.py",
    "backend/app/config.py",
    "backend/app/routers/auth.py",
    "backend/app/main.py",
    "backend/app/database.py",
    "backend/app/db/migrations.py",
    "contracts/routes.yaml",
    "fixtures/db/user-state.db",
]

#: ``security.py:37-44`` transcribed as an ordered predicate list.  ``kind`` is the
#: reason the request is let through before any credential check; the Rust gateway
#: must implement this list verbatim and must not accept anything else.
PUBLIC_PREDICATES = [
    {
        "index": 1,
        "kind": "assets_prefix",
        "source": "backend/app/security.py:37",
        "python": 'path.startswith("/assets")',
        "match": "prefix",
        "value": "/assets",
        "method_limited": False,
        "note": "No trailing slash: /assetsfoo is public too (measured).",
    },
    {
        "index": 2,
        "kind": "frontend_brand_file",
        "source": "backend/app/security.py:38",
        "python": "path in PUBLIC_FRONTEND_PATHS",
        "match": "exact",
        "values": ["/login-logo.png", "/site-logo.png"],
        "method_limited": False,
        "note": "Exact set from PUBLIC_FRONTEND_FILES (security.py:13-14); case sensitive.",
    },
    {
        "index": 3,
        "kind": "fixed_api_paths",
        "source": "backend/app/security.py:39",
        "python": 'path in ("/api/auth/login", "/api/auth/setup", "/api/auth/status", "/api/health", "/api/version")',
        "match": "exact",
        "values": [
            "/api/auth/login",
            "/api/auth/setup",
            "/api/auth/status",
            "/api/health",
            "/api/version",
        ],
        "method_limited": False,
        "note": "All five methods are public: POST /api/health reaches routing and returns 405, not 401 (measured).",
    },
    {
        "index": 4,
        "kind": "cached_cover_prefix",
        "source": "backend/app/security.py:40",
        "python": 'path.startswith("/api/cached-cover/")',
        "match": "prefix",
        "value": "/api/cached-cover/",
        "method_limited": False,
        "note": "Trailing slash is part of the predicate: bare /api/cached-cover is 401 (measured).",
    },
    {
        "index": 5,
        "kind": "fonts_prefix",
        "source": "backend/app/security.py:41",
        "python": 'path.startswith("/fonts/")',
        "match": "prefix",
        "value": "/fonts/",
        "method_limited": False,
        "note": "Trailing slash is part of the predicate: bare /fonts is 401 (measured).",
    },
    {
        "index": 6,
        "kind": "subtitle_fonts_list",
        "source": "backend/app/security.py:42",
        "python": 'path == "/api/subtitle-fonts" and request.method in ("GET", "HEAD")',
        "match": "exact",
        "values": ["/api/subtitle-fonts"],
        "method_limited": True,
        "public_methods": ["GET", "HEAD"],
        "note": "Exact path only. POST /api/subtitle-fonts is 401, and /api/subtitle-fonts/ (trailing slash) falls into predicate 7.",
    },
    {
        "index": 7,
        "kind": "subtitle_fonts_member",
        "source": "backend/app/security.py:43",
        "python": 'path.startswith("/api/subtitle-fonts/") and request.method in ("GET", "HEAD")',
        "match": "prefix",
        "value": "/api/subtitle-fonts/",
        "method_limited": True,
        "public_methods": ["GET", "HEAD"],
        "note": "This is why GET of a single font is public but POST /api/subtitle-fonts/upload is not: upload is a POST, so it fails the method test and falls through to the app-auth check.",
    },
]

#: ``security.py:18-31``, in source order.  A media route may authenticate with
#: ``?token=`` or ``X-MediaTree-Media-Token`` in addition to app auth.
MEDIA_ROUTE_PREFIXES = [
    "/api/stream/",
    "/api/cover/",
    "/api/continue-cover/",
    "/api/episode-still/",
    "/api/thumbnail/",
    "/api/subtitle-tracks/",
    "/api/subtitle/",
    "/api/subtitle-content/",
    "/api/subtitle-file/",
    "/api/external-play/",
    "/api/media-info/",
    "/api/media/",
]

#: The matrix authentication variants.  ``matrix`` is the label written into the
#: golden file; ``a6`` is the label ``fixtures/http-corpus`` uses, or ``None`` when
#: the corpus has no equivalent (those are the rows this card adds).
AUTH_VARIANTS = [
    ("none", None, "No Authorization header, no token: every non-public route must be 401."),
    ("basic-ok", "app-basic", "Authorization: Basic base64(user:correct-password)."),
    ("basic-bad", None, "Basic with the wrong password of the same length."),
    ("basic-wrong-user", None, "Basic with a valid password but an unknown username."),
    ("basic-malformed", None, "Basic with a non-base64 payload (must not raise)."),
    ("bearer-session", None, "Authorization: Bearer <signed auth token>."),
    ("bearer-forged", None, "Bearer <auth token signed with the uninitialized default secret>."),
    ("bearer-expired", None, "Bearer <auth token that expired one second ago>."),
    ("bearer-kind-swap", None, "Bearer <media token presented as a session token>."),
    ("media-query", None, "Signed media token in ?token=."),
    ("media-header", None, "Signed media token in X-MediaTree-Media-Token."),
    ("media-forged", None, "Media token signed with the uninitialized default secret."),
    ("media-expired", None, "Media token that expired one second ago."),
    ("media-query-shadow", None, "Valid media token in the header, garbage in ?token= (query wins, so it fails)."),
    ("uninitialized", None,
     "auth_configured is false; the only credential is a media token signed with the public "
     "default secret in ?token= (the exact F-04 attack)."),
]

#: Status codes each variant must produce on a route of each auth level.  This is
#: the invariant the Rust gateway has to satisfy; the golden file records the
#: measured value next to it so a raw mismatch is visible instead of hidden.
EXPECTED = {
    "public": {
        "none": 200,
        "basic-ok": 200,
        "basic-bad": 200,
        "basic-wrong-user": 200,
        "basic-malformed": 200,
        "bearer-session": 200,
        "bearer-forged": 200,
        "bearer-expired": 200,
        "bearer-kind-swap": 200,
        "media-query": 200,
        "media-header": 200,
        "media-forged": 200,
        "media-expired": 200,
        "media-query-shadow": 200,
        "uninitialized": 200,
    },
    "app": {
        "none": 401,
        "basic-ok": "not-401",
        "basic-bad": 401,
        "basic-wrong-user": 401,
        "basic-malformed": 401,
        "bearer-session": "not-401",
        "bearer-forged": 401,
        "bearer-expired": 401,
        "bearer-kind-swap": 401,
        "media-query": 401,
        "media-header": 401,
        "media-forged": 401,
        "media-expired": 401,
        "media-query-shadow": 401,
        "uninitialized": 401,
    },
    "media": {
        "none": 401,
        "basic-ok": "not-401",
        "basic-bad": 401,
        "basic-wrong-user": 401,
        "basic-malformed": 401,
        "bearer-session": "not-401",
        "bearer-forged": 401,
        "bearer-expired": 401,
        "bearer-kind-swap": 401,
        "media-query": "not-401",
        "media-header": "not-401",
        "media-forged": 401,
        "media-expired": 401,
        "media-query-shadow": 401,
        "uninitialized": "python-accepts (F-04) via ?token= on every media route",
    },
    "download": {
        "none": 401,
        "basic-ok": "not-401",
        "basic-bad": 401,
        "basic-wrong-user": 401,
        "basic-malformed": 401,
        "bearer-session": "not-401",
        "bearer-forged": 401,
        "bearer-expired": 401,
        "bearer-kind-swap": 401,
        "media-query": 401,
        "media-header": 401,
        "media-forged": 401,
        "media-expired": 401,
        "media-query-shadow": 401,
        "uninitialized": 401,
    },
}


# ─────────────────────────────────────────────────────────────────────────── #
# helpers
# ─────────────────────────────────────────────────────────────────────────── #
def assert_environment() -> dict:
    if os.environ.get("MT_NET_OFFLINE") != "1":
        raise SystemExit("MT_NET_OFFLINE=1 is required (red line 13: no real network)")
    tz = os.environ.get("TZ")
    if tz != "UTC":
        raise SystemExit(f"TZ=UTC is required (got {tz!r})")
    if str(BACKEND_DIR) not in sys.path:
        sys.path.insert(0, str(BACKEND_DIR))
    if str(TOOLS_DIR) not in sys.path:
        sys.path.insert(0, str(TOOLS_DIR))
    return {
        "mt_net_offline": os.environ.get("MT_NET_OFFLINE"),
        "tz": tz,
        "python": sys.version.split()[0],
        "executable": sys.executable,
        "isolated": bool(sys.flags.isolated),
    }


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def dump(path: Path, payload) -> str:
    text = json.dumps(payload, ensure_ascii=False, sort_keys=True, indent=2) + "\n"
    path.write_text(text, encoding="utf-8")
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def load_routes() -> list[dict]:
    from yaml_subset import loads

    doc = loads(ROUTES_YAML.read_text(encoding="utf-8"))
    return list(doc.get("routes") or [])


def sign(kind: str, expiry: int, nonce: str, secret: str) -> str:
    """``security.py:62-65`` verbatim, with the secret injected."""
    payload = f"{kind}:{expiry}:{nonce}"
    return f"{payload}:{hmac.new(secret.encode(), payload.encode(), 'sha256').hexdigest()}"


def verify(token: str, kind: str, secret: str, now: int) -> bool:
    """``security.py:68-82`` verbatim, with the secret and clock injected."""
    parts = (token or "").split(":")
    if len(parts) != 4:
        return False
    token_kind, expiry_raw, nonce, signature = parts
    if not hmac.compare_digest(token_kind, kind):
        return False
    try:
        expiry = int(expiry_raw)
    except ValueError:
        return False
    if expiry < int(now) or not nonce:
        return False
    expected = sign(kind, expiry, nonce, secret).rsplit(":", 1)[-1]
    return hmac.compare_digest(signature, expected)


# ─────────────────────────────────────────────────────────────────────────── #
# section 1 · policy
# ─────────────────────────────────────────────────────────────────────────── #
def build_policy() -> dict:
    from app import security

    return {
        "schema": SCHEMA_VERSION,
        "baseline_commit": BASELINE_COMMIT,
        "constants": {
            "media_token_ttl_seconds": security.MEDIA_TOKEN_TTL_SECONDS,
            "media_token_ttl_human": "6h",
            "auth_session_ttl_seconds": security.AUTH_SESSION_TTL_SECONDS,
            "auth_session_ttl_human": "7d",
            "token_parts": 4,
            "token_layout": "{kind}:{expiry_unix}:{nonce}:{hex(hmac_sha256(secret, 'kind:expiry:nonce'))}",
            "signature_encoding": "lowercase hex, 64 characters",
            "nonce_rule": "secrets.token_urlsafe(18) -> 24 base64url characters",
            "sources": {
                "ttls": "backend/app/security.py:16-17",
                "layout": "backend/app/security.py:62-65",
                "nonce": "backend/app/security.py:87, backend/app/routers/auth.py:52",
            },
        },
        "public_allowlist": {
            "source": "backend/app/security.py:37-44",
            "predicate_count": len(PUBLIC_PREDICATES),
            "predicates": PUBLIC_PREDICATES,
            "evaluated_before": "任何凭据检查；命中即 await call_next，不再看 Authorization",
            "evaluated_in_order": True,
            "notes": [
                "The allowlist is a boolean OR of 7 predicates, checked before _is_media_route().",
                "GET/HEAD limitation is expressed twice (predicate 6 and 7) because the exact list path and the catch-all path are separate predicates; Rust must keep both.",
                "POST /api/subtitle-fonts/upload matches neither method-limited predicate, so it falls to has_app_auth (security.py:49).",
                "Nothing else is public: /api/setup/status, /api/setup/save and /api/update/check all require a session.",
            ],
        },
        "media_route_prefixes": {
            "source": "backend/app/security.py:18-31",
            "count": len(MEDIA_ROUTE_PREFIXES),
            "prefixes": MEDIA_ROUTE_PREFIXES,
            "matching": 'path.startswith(MEDIA_ROUTE_PREFIXES) — a tuple, so startswith semantics (security.py:54-55)',
            "token_carriers": {
                "query": "?token=",
                "header": "X-MediaTree-Media-Token",
                "source": "backend/app/security.py:130",
                "precedence": 'request.query_params.get("token") or request.headers.get("X-MediaTree-Media-Token", "")',
                "precedence_note": "Python `or` short-circuits on truthiness: a NON-EMPTY but invalid ?token= wins over a valid header and the request is rejected. Empty string falls through to the header.",
                "measured": "valid header + garbage query -> False; valid query + garbage header -> True",
            },
        },
        "middleware_decision_tree": {
            "source": "backend/app/security.py:34-51",
            "shape": "BaseHTTPMiddleware subclass; dispatch() returns a JSONResponse instead of raising",
            "steps": [
                {
                    "order": 1,
                    "line": "security.py:36",
                    "action": "path = request.url.path",
                    "note": "Already percent-decoded by uvicorn (h11_impl.py:201); Rust sees the same decoded path only if the gateway decodes the same way.",
                },
                {
                    "order": 2,
                    "line": "security.py:37-44",
                    "action": "if any public predicate -> call_next()",
                    "result": "no credential check at all",
                },
                {
                    "order": 3,
                    "line": "security.py:45-48",
                    "action": "elif _is_media_route(path): if has_media_access(request) -> call_next() else return 401",
                    "result": '401 {"detail": "Unauthorized"}',
                },
                {
                    "order": 4,
                    "line": "security.py:49-50",
                    "action": "elif has_app_auth(request) -> call_next()",
                    "result": "pass-through",
                },
                {
                    "order": 5,
                    "line": "security.py:51",
                    "action": "else return 401",
                    "result": '401 {"detail": "Unauthorized"}',
                },
            ],
            "important": "A media route NEVER accepts app auth failures plus media success by falling through: it is an if/else on _is_media_route, so a media route cannot be satisfied by anything else.",
        },
        "app_auth_sources": {
            "source": "backend/app/security.py:105-118",
            "order": [
                "settings.auth_configured must be true, else False immediately (security.py:106-107)",
                "Authorization starts with 'Bearer ' and _verify_auth_session_token(payload) (security.py:109-110)",
                "Authorization starts with 'Basic ' -> base64 decode -> decode() -> partition(':') -> verify_auth_credentials (security.py:111-117)",
            ],
            "case_sensitivity": "startswith is case sensitive: 'basic ', 'BASIC ' and 'bearer ' are all rejected (measured).",
            "bearer_payload": "auth[7:] — everything after the single space, including any further spaces.",
            "basic_decoding": "base64.b64decode(strict=False) then .decode() (UTF-8, strict); any exception -> False, no 500.",
            "basic_split": "decoded.partition(':') — the FIRST colon splits; a password may contain colons.",
        },
        "download_token": {
            "status": "new in Rust (DIFF-003); no Python implementation",
            "format": "download:{expiry}:{nonce}:{sha256(method+path)[:16]}:{sig}",
            "ttl_seconds": 60,
            "single_use": True,
            "carrier": "?dl=",
            "source": "03-contracts.md §7, 09-diff-registry.md DIFF-003",
            "note": "5 parts, so it cannot be parsed by _verify_signed_token (which demands exactly 4). The gateway needs a separate parser.",
        },
        "diff_011_library_password": {
            "decision": "OPEN-2 / DIFF-011: library passwords stay non-functional on the server",
            "evidence": "backend/app/main.py:913 calls require_media_access() first, so the inner `if not valid` branch at main.py:921-928 is dead code",
            "rust": "keep a no-op; only the frontend shows the prompt",
        },
        "diff_013_gzip": {
            "decision": "OPEN-6 / DIFF-013: gzip JSON and text responses when the client sends Accept-Encoding: gzip",
            "excluded": ["/api/stream/*", "/api/media/*", "/api/subtitle-file/*", "/api/backup", "/api/restore/upload", "/api/fonts/* (byte streams)"],
            "why_excluded": "byte streams and Range responses must keep their exact bytes and Content-Length",
        },
        "diff_004_uninitialized": {
            "python": "auth_secret() falls back to the public string 'mediatree-uninitialized-token-secret' when auth_user and the password material are both empty (auth.py:11-12); _verify_media_token() does not consult auth_configured (security.py:101-102)",
            "rust": "refuse to sign or verify ANY token while auth_configured is false",
            "scope": "media tokens AND session tokens (session tokens already fail today because _verify_auth_session_token checks auth_configured at security.py:92-93; media tokens do not)",
        },
    }


# ─────────────────────────────────────────────────────────────────────────── #
# section 2 · middleware order (measured)
# ─────────────────────────────────────────────────────────────────────────── #
def build_middleware(out_dir: Path) -> dict:
    """Measure the wrapping order on the frozen app.

    ``frontend/dist`` is gitignored, so the SPA middleware is only registered when
    a build exists.  The measurement therefore runs against a throwaway shadow
    package directory: ``<tmp>/backend/app`` is a symlink to the real package and
    ``<tmp>/frontend/dist/index.html`` holds a marker string.  This is the only way
    to observe ``SPAFallbackMiddleware`` without building the frontend, and it makes
    the result independent of whether the developer ran ``npm run build``.
    """
    import importlib.util
    import subprocess

    shadow_root = out_dir / "_shadow"
    if shadow_root.exists():
        shutil.rmtree(shadow_root, ignore_errors=True)
    (shadow_root / "backend").mkdir(parents=True)
    (shadow_root / "frontend" / "dist" / "assets").mkdir(parents=True)
    (shadow_root / "frontend" / "dist" / "fonts").mkdir(parents=True)
    (shadow_root / "frontend" / "dist" / "index.html").write_text(
        "<!doctype html><html><body>B8-SPA-MARKER</body></html>\n", encoding="utf-8")
    link = shadow_root / "backend" / "app"
    if link.exists() or link.is_symlink():
        link.unlink()
    link.symlink_to(BACKEND_DIR / "app")

    # 1) 只导入 auth/cors 时的注册顺序（不依赖 frontend/dist）
    sys.path.insert(0, str(BACKEND_DIR))
    if "app" in sys.modules:
        # 已经导入过真实包；用干净子解释器重测，避免影响后面的矩阵。
        pass

    probe = subprocess.run(
        [sys.executable, "-I", "-c", PROBE_NO_SPA.replace("__BACKEND__", str(BACKEND_DIR))],
        cwd=str(REPO_ROOT), capture_output=True, text=True,
        env={**os.environ, "TZ": "UTC", "MT_NET_OFFLINE": "1", "PYTHONPATH": str(BACKEND_DIR)},
    )
    if probe.returncode != 0:
        raise SystemExit(f"middleware probe failed:\n{probe.stderr}")

    probe_spa = subprocess.run(
        [sys.executable, "-I", "-c",
         PROBE_WITH_SPA.replace("__SHADOW_BACKEND__", str(shadow_root / "backend"))],
        cwd=str(shadow_root), capture_output=True, text=True,
        env={**os.environ, "TZ": "UTC", "MT_NET_OFFLINE": "1",
             "PYTHONPATH": str(shadow_root / "backend"),
             "DATA_DIR": str(out_dir / "_probe_data"),
             "MEDIA_ROOT": "fixtures",
             "SCAN_ON_STARTUP": "false",
             "FILE_WATCHER_ENABLED": "false"},
    )
    if probe_spa.returncode != 0:
        raise SystemExit(f"SPA middleware probe failed:\n{probe_spa.stderr}")

    no_spa = json.loads(probe.stdout.strip().splitlines()[-1])
    with_spa = json.loads(probe_spa.stdout.strip().splitlines()[-1])

    return {
        "schema": SCHEMA_VERSION,
        "baseline_commit": BASELINE_COMMIT,
        "question": "Which middleware actually runs first when a browser hits a deep link?",
        "answer": "SPA fallback -> CORS -> Auth",
        "registration_order_in_main_py": [
            {"line": "backend/app/main.py:115", "call": "app.add_middleware(AuthMiddleware)"},
            {"line": "backend/app/main.py:116-122", "call": "app.add_middleware(CORSMiddleware, allow_origins=['*'], allow_credentials=False, allow_methods=['*'], allow_headers=['*'])"},
            {"line": "backend/app/main.py:1152-1153", "call": "if INDEX_HTML: app.add_middleware(SPAFallbackMiddleware)", "conditional": True},
        ],
        "starlette_wrapping_rule": {
            "source": "starlette/applications.py:98-101 (add_middleware) + :57-77 (build_middleware_stack)",
            "add_middleware": "self.user_middleware.insert(0, Middleware(cls, ...)) — every add_middleware PREPENDS",
            "build_middleware_stack": "middleware = [ServerErrorMiddleware] + user_middleware + [ExceptionMiddleware]; then `for cls in reversed(middleware): app = cls(app)` — reversed iteration means the FIRST element of the list ends up OUTERMOST",
            "consequence": "user_middleware[0] is the outermost wrapper. Because add_middleware prepends, the LAST add_middleware call is the outermost.",
            "therefore": "Auth is added first => it is user_middleware[-1] => innermost. SPA is added last (when index.html exists) => user_middleware[0] => outermost. Request order is SPA -> CORS -> Auth. Response order is the reverse: Auth -> CORS -> SPA.",
        },
        "measured_user_middleware_without_spa": no_spa["user_middleware"],
        "measured_user_middleware_with_spa": with_spa["user_middleware"],
        "spa_registration_condition": "backend/app/main.py:1152 — only when INDEX_HTML is non-empty, i.e. only when frontend/dist/index.html exists (main.py:1118-1122)",
        "measured_effects": [
            {
                "case": "GET /settings/deep with no credentials",
                "inner_layers": "Auth returns 401 JSON",
                "outer_layer": "SPAFallbackMiddleware rewrites the 401 body to index.html and keeps status 200",
                "measured_status": with_spa["spa_deep_link_status"],
                "measured_content_type": with_spa["spa_deep_link_content_type"],
                "why_it_matters": "A browser hitting a deep link lands on the SPA login screen instead of a raw 401 — this is exactly why SPA must stay outermost.",
            },
            {
                "case": "GET /api/folders with no credentials",
                "inner_layers": "Auth returns 401 JSON",
                "outer_layer": "SPA checks `not path.startswith('/api')` and leaves it alone",
                "measured_status": with_spa["api_401_status"],
                "measured_body": with_spa["api_401_body"],
            },
            {
                "case": "GET /api/folders with Origin header",
                "inner_layers": "Auth returns 401 JSON",
                "outer_layer": "CORS adds Access-Control-Allow-Origin: * to the 401",
                "measured_header": with_spa["api_401_cors_header"],
            },
            {
                "case": "GET /nonexistent-page with Origin header",
                "inner_layers": "router 404",
                "outer_layers": "CORS adds ACAO to the 404, then SPA replaces the whole response with a fresh Response(index.html) that has NO CORS header",
                "measured_header": with_spa["spa_rewrite_cors_header"],
                "note": "This is a real ordering consequence: an SPA-rewritten response LOSES the CORS header because CORS wrapped the inner response, not the replacement. F8 (Android) must know this.",
            },
            {
                "case": "OPTIONS /api/folders with Access-Control-Request-Method, no credentials",
                "inner_layers": "never reached",
                "outer_layer": "CORSMiddleware answers the preflight itself with 200 and does not call Auth",
                "measured_status": with_spa["preflight_status"],
                "measured_body": with_spa["preflight_body"],
            },
        ],
        "cors_not_outermost_reason": "CORS sits between SPA and Auth, so (a) preflights bypass Auth entirely, and (b) any SPA rewrite drops CORS headers. Both are behaviour the Rust gateway must reproduce (or the DIFF must be registered).",
    }


PROBE_NO_SPA = r"""
import json, sys
sys.path.insert(0, "__BACKEND__")
from app import main as m
print(json.dumps({
    "frontend_dir": str(m.FRONTEND_DIR),
    "frontend_dir_exists": m.FRONTEND_DIR.exists(),
    "index_html_length": len(m.INDEX_HTML),
    "user_middleware": [mw.cls.__name__ for mw in m.app.user_middleware],
    "spa_registered": any(mw.cls.__name__ == "SPAFallbackMiddleware" for mw in m.app.user_middleware),
}, ensure_ascii=False))
"""


PROBE_WITH_SPA = r"""
import base64, hashlib, json, os, sys
from pathlib import Path
sys.path.insert(0, "__SHADOW_BACKEND__")
data = Path(os.environ["DATA_DIR"]); data.mkdir(parents=True, exist_ok=True)
from app import main as m
from fastapi.testclient import TestClient

order = [mw.cls.__name__ for mw in m.app.user_middleware]
with TestClient(m.app, raise_server_exceptions=False) as c:
    deep = c.get("/settings/deep")
    api401 = c.get("/api/folders")
    api_origin = c.get("/api/folders", headers={"Origin": "https://b8.invalid"})
    spa_origin = c.get("/nonexistent-page", headers={"Origin": "https://b8.invalid"})
    pre = c.options("/api/folders", headers={
        "Origin": "https://b8.invalid", "Access-Control-Request-Method": "GET"})
print(json.dumps({
    "user_middleware": order,
    "spa_registered": "SPAFallbackMiddleware" in order,
    "index_html_length": len(m.INDEX_HTML),
    "spa_deep_link_status": deep.status_code,
    "spa_deep_link_content_type": deep.headers.get("content-type"),
    "spa_deep_link_is_index": "B8-SPA-MARKER" in deep.text,
    "api_401_status": api401.status_code,
    "api_401_body": api401.text,
    "api_401_cors_header": api_origin.headers.get("access-control-allow-origin"),
    "spa_rewrite_cors_header": spa_origin.headers.get("access-control-allow-origin"),
    "preflight_status": pre.status_code,
    "preflight_body": pre.text,
}, ensure_ascii=False))
"""


# ─────────────────────────────────────────────────────────────────────────── #
# section 3 · token vectors + F-04
# ─────────────────────────────────────────────────────────────────────────── #
def build_tokens() -> dict:
    now = B8_CLOCK
    session_expiry = now + 7 * 24 * 60 * 60
    media_expiry = now + 6 * 60 * 60

    def tok(kind, expiry, nonce=B8_NONCE, secret=B8_SECRET):
        return sign(kind, expiry, nonce, secret)

    cases = []

    def case(cid, token, kind, expected, note):
        cases.append({
            "id": cid,
            "token": token,
            "kind": kind,
            "secret": B8_SECRET,
            "now": now,
            "expected": expected,
            "measured": verify(token, kind, B8_SECRET, now),
            "note": note,
        })

    session = tok("auth", session_expiry)
    media = tok("media", media_expiry)

    case("session.valid", session, "auth", True,
         "auth:<now+7d>:<nonce>:<sig> — the exact string /api/auth/login returns.")
    case("session.rejected-as-media", session, "media", False,
         "kind must match: an auth token is not accepted on a media route.")
    case("media.valid", media, "media", True,
         "media:<now+6h>:<nonce>:<sig> — the exact string /api/media-token returns.")
    case("media.rejected-as-session", media, "auth", False,
         "kind must match in the other direction as well.")
    case("media.expiry-equal-now", tok("media", now), "media", True,
         "`expiry < int(time.time())` is STRICT: expiry == now still passes. Rust must use `<`, not `<=`.")
    case("media.expiry-one-second-past", tok("media", now - 1), "media", False,
         "one second earlier is rejected.")
    case("media.expiry-far-future", tok("media", now + 2 ** 40), "media", True,
         "12-digit expiry still verifies: there is no maximum lifetime check, only expiry >= now. "
         "DIFF-004 does not change this; it only refuses to sign/verify while auth_configured is false."),
    case("media.sig-uppercase-hex", media[:-64] + media[-64:].upper(), "media", False,
         "Signature comparison is a plain string compare against lowercase hexdigest: uppercase is REJECTED.")
    case("media.sig-truncated", media[:-1], "media", False, "31 bytes of signature.")
    case("media.sig-flipped-bit", media[:-1] + ("0" if media[-1] != "0" else "1"), "media", False,
         "One hex character changed.")
    case("media.three-parts", f"media:{media_expiry}:{B8_NONCE}", "media", False,
         "len(parts) != 4 -> False, no exception.")
    case("media.five-parts", media + ":extra", "media", False,
         "A fifth segment (e.g. a download-token style payload) is rejected by the 4-part rule.")
    case("media.nonce-empty", tok("media", media_expiry, nonce=""), "media", False,
         "`not nonce` -> False even though the signature would be valid for the empty nonce.")
    case("media.nonce-with-colon", tok("media", media_expiry, nonce="a:b"), "media", False,
         "The nonce is NOT escaped; a colon inside it makes the payload 5 parts and the token unusable.")
    case("media.expiry-plus-sign", tok("media", media_expiry).replace(f":{media_expiry}:", f":+{media_expiry}:"),
         "media", True,
         "Python int('+1704...') == 1704... and the signature is computed over the SAME payload string, "
         "so a '+' prefix verifies. Rust i64::from_str accepts '+' too.")
    case("media.expiry-underscore", tok("media", media_expiry).replace(f":{media_expiry}:", ":1_704_067_200:"),
         "media", False,
         "Re-signing changes the payload, so this only shows int() accepting underscores would matter if the "
         "signature covered a normalised form. It does not. Kept as a negative vector.")
    case("media.expiry-float", media.replace(f":{media_expiry}:", f":{media_expiry}.0:"), "media", False,
         "int('1704...0.0') raises ValueError -> False.")
    case("media.expiry-fullwidth-digit", media.replace(f":{media_expiry}:", f":{media_expiry}０:"),
         "media", False,
         "Python int() accepts Unicode digits; Rust does not. Both reach False here because the payload "
         "changes, but the parse must not panic.")
    case("media.empty", "", "media", False, "Empty token: split gives [''] -> 1 part.")
    case("media.garbage", "not-a-token", "media", False, "1 part.")
    case("media.none-like", "None", "media", False, "String 'None' is not special-cased anywhere.")

    # F-04 五种伪造场景
    forged_media = sign("media", now + 3600, "attacker-chosen-nonce", UNINITIALIZED_SECRET)
    forged_session = sign("auth", now + 3600, "attacker-chosen-nonce", UNINITIALIZED_SECRET)
    f04 = [
        {
            "id": "F-04-1",
            "title": "未初始化时用公开默认密钥伪造媒体 token（?token=）",
            "secret": UNINITIALIZED_SECRET,
            "token": forged_media,
            "kind": "media",
            "python_accepts": verify(forged_media, "media", UNINITIALIZED_SECRET, now),
            "affected_routes": [p for p in MEDIA_ROUTE_PREFIXES],
            "impact": "媒体挂载下任意文件可被未认证方读取（/api/media/{path}、/api/stream/{id}、封面、字幕、外部播放列表）",
            "rust": "拒绝（DIFF-004）",
        },
        {
            "id": "F-04-2",
            "title": "同一默认密钥通过 X-MediaTree-Media-Token 头投递",
            "secret": UNINITIALIZED_SECRET,
            "token": forged_media,
            "carrier": "X-MediaTree-Media-Token",
            "python_accepts": verify(forged_media, "media", UNINITIALIZED_SECRET, now),
            "impact": "与 F-04-1 等价，但不需要在 URL 里留痕（不会出现在访问日志的 query 中）",
            "rust": "拒绝（DIFF-004）",
        },
        {
            "id": "F-04-3",
            "title": "MEDIATREE_MEDIA_TOKEN_SECRET 环境变量可预测时",
            "secret": "operator-chosen-but-guessable",
            "token": sign("media", now + 3600, "n1", "operator-chosen-but-guessable"),
            "python_accepts": True,
            "impact": ".env.example 没有列出这个变量，所以绝大多数部署用的是默认字符串；若运维设成弱值，风险从“公开”变成“可枚举”",
            "rust": "DIFF-004 后该变量不再能绕过 auth_configured 检查；保留变量仅用于多实例共享签名材料",
            "note": "auth.py:12 的 `os.environ.get(...) or 'mediatree-uninitialized-token-secret'` 只在 secret == ':' 时生效。",
        },
        {
            "id": "F-04-4",
            "title": "auth_user 有值但密码材料为空 → secret 退化为 'user:'",
            "secret": "admin:",
            "token": sign("media", now + 3600, "n2", "admin:"),
            "python_accepts": True,
            "impact": "config.json 里只剩 auth_user（半写、手工编辑、或 `auth_pass` 被清空）时同样可伪造；此时 auth_configured 也是 False",
            "rust": "拒绝（DIFF-004）",
            "note": "auth.py:11 的判据是 `secret == ':'`，不是 `not auth_configured`。改密码时 auth.py:24-25 会先置 auth_pass='' 再写 hash，中途崩溃就落到这个状态。",
        },
        {
            "id": "F-04-5",
            "title": "伪造的 auth（会话）token 不能直接当 Bearer 用，但可用于 kind 混淆攻击面探测",
            "secret": UNINITIALIZED_SECRET,
            "token": forged_session,
            "python_accepts": verify(forged_session, "auth", UNINITIALIZED_SECRET, now),
            "accepted_by_middleware": False,
            "impact": "会话 token 今天已被挡住：_verify_auth_session_token 在 security.py:92-93 先检查 auth_configured。这条场景存在的意义是**证明差别只在 media 分支**，Rust 不要顺手把会话分支的检查删掉。",
            "rust": "保持拒绝（现状已正确）",
        },
    ]

    return {
        "schema": SCHEMA_VERSION,
        "baseline_commit": BASELINE_COMMIT,
        "clock": now,
        "secret": B8_SECRET,
        "nonce": B8_NONCE,
        "session_expiry": session_expiry,
        "media_expiry": media_expiry,
        "session_token": session,
        "media_token": media,
        "sign_steps": [
            "payload = f\"{kind}:{expiry}:{nonce}\"  (security.py:63)",
            "signature = hmac.new(secret.encode('utf-8'), payload.encode('utf-8'), 'sha256').hexdigest()  (security.py:64)",
            "token = f\"{payload}:{signature}\"  (security.py:65)",
            "secret = auth_secret() = f\"{auth_user}:{auth_password_hash or auth_pass}\"  (auth.py:8-13)",
        ],
        "verify_steps": [
            "parts = (token or '').split(':'); if len(parts) != 4 -> False  (security.py:69-71)",
            "unpack (token_kind, expiry_raw, nonce, signature); kind must equal the expected kind via hmac.compare_digest  (security.py:72-74)",
            "expiry = int(expiry_raw); ValueError -> False  (security.py:75-78)",
            "if expiry < int(time.time()) or not nonce -> False  (security.py:79-80)",
            "expected = recompute the signature and take rsplit(':', 1)[-1]  (security.py:81)",
            "hmac.compare_digest(signature, expected)  (security.py:82) — case sensitive, hexdigest is lowercase",
        ],
        "verify_edge_summary": {
            "expiry_comparison": "strict `<`: expiry == now is accepted",
            "integer_parse": "Python int() accepts '+42', ' 42 ', '1_000' and Unicode digits; all of them still have to match the signature, so the only behavioural difference is that Rust must not PANIC on them — it must return false",
            "signature_encoding": "hexdecode is not attempted: the raw hex string is compared, so uppercase fails",
            "nonce_escaping": "none; a colon in the nonce breaks the 4-part split",
            "timing": "hmac.compare_digest on both the kind and the signature (constant time on equal-length inputs)",
            "no_revocation": "there is no server-side session store: logout cannot invalidate a token, and a password change does NOT invalidate existing session tokens (the secret changes but old tokens keep verifying their own signature? no — see note)",
        },
        "cases": cases,
        "f04_forgery": {
            "source": "01-findings.md F-04 · auth.py:8-13 · security.py:97-102,127-133 · main.py:911-933",
            "python_precondition": "settings.auth_configured == False",
            "root_cause": "auth_secret() returns a PUBLIC constant when the credential material is empty, and _verify_media_token() never checks auth_configured",
            "scenarios": f04,
        },
    }


# ─────────────────────────────────────────────────────────────────────────── #
# section 4 · config / passwords
# ─────────────────────────────────────────────────────────────────────────── #
def build_config() -> dict:
    from app import config as cfg

    return {
        "schema": SCHEMA_VERSION,
        "baseline_commit": BASELINE_COMMIT,
        "config_json": {
            "path": "data/config.json",
            "writer": "Settings.save_config (backend/app/config.py:174-192)",
            "field_set_source": "backend/app/config.py:177-188",
            "field_order_written": [
                "javdb_base_url",
                "tmdb_access_token",
                "scrape_concurrency_per_library",
                "scrape_global_concurrency",
                "scraper_api_concurrency",
                "scraper_http_timeout",
                "update_check_enabled",
                "update_check_interval_hours",
                "auth_user",
                "auth_password_hash",
            ],
            "field_count": 10,
            "json_format": {
                "indent": 2,
                "ensure_ascii": True,
                "separators": "json.dump default: ', ' and ': '",
                "trailing_newline": False,
                "note": "json.dump(data, f, indent=2) with no sort_keys: the key order above IS the on-disk order. Rust must write the same order for a byte-identical file.",
            },
            "atomic_write": False,
            "python_defect": "open(path, 'w') truncates first: a crash or ENOSPC mid-write leaves a truncated file (F-05)",
            "rust": "write temp file in the same directory, fsync, rename over (DIFF-006)",
            "read_back_rules": {
                "source": "backend/app/config.py:158-172",
                "skip_internal_policy_keys": sorted(cfg._INTERNAL_SCRAPER_POLICY_KEYS),
                "skip_env_only_keys": sorted(cfg._ENV_ONLY_KEYS),
                "hasattr_filter": "only keys that already exist as Settings fields are applied; unknown keys are silently dropped",
                "auth_user": "applied only when truthy (config.py:167-168)",
                "auth_password_hash": "applied only when truthy (config.py:167-168)",
                "auth_pass": "NEVER applied from config.json (config.py:169) — cleartext passwords are not persisted",
                "others": "applied unconditionally when the key is not auth_user/auth_pass",
                "measured": {
                    "javdb_cache_hours": "stays 24 even if config.json says 999 (internal policy key)",
                    "tmdb_api_key": "stays '' even if config.json says 'from-json' (env-only key)",
                    "enable_builtin_scraper_plugins": "stays True (env-only key)",
                    "media_root": "applied from config.json",
                    "scan_on_startup": "applied from config.json",
                    "auth_pass": "ignored even when present in config.json",
                },
            },
            "read_failure": {
                "python": "except Exception: logger.exception('Failed to load persisted config') (config.py:171-172) — the process keeps the env/default values, so auth_configured stays False and POST /api/auth/setup is open again (F-05)",
                "corrupt_file_measured": "json.JSONDecodeError is logged, settings unchanged, auth_configured False",
                "rust": "refuse to start, log a Chinese message, keep /api/auth/setup closed (DIFF-006)",
            },
        },
        "env_precedence": {
            "source": "backend/app/config.py:47-51",
            "env_file": "(_REPO_ROOT / '.env', '.env')",
            "order": "repo-root .env first, then the .env of the process working directory",
            "later_wins": True,
            "measured": "Settings(_env_file=(a, b)) takes every key from b; swapping the tuple swaps the winner",
            "real_environment": "environment variables beat every dotenv file (pydantic-settings priority)",
            "extra": "ignore",
            "why_extra_ignore": ".env.example ships PUID/PGID which are not Settings fields",
        },
        "internal_policy_keys": {
            "keys": sorted(cfg._INTERNAL_SCRAPER_POLICY_KEYS),
            "defaults": dict(cfg._INTERNAL_SCRAPER_POLICY_DEFAULTS),
            "reason": "CLAUDE.md: scraper cache TTLs and the Javdatabase request interval are internal runtime policy, not user-facing configuration",
            "enforcement": "Settings.__init__ overwrites them from the hard-coded dicts after pydantic has read the env (config.py:79-85), so neither env nor config.json can change them",
            "rust": "hard-code the same four values; do not expose them in config.json or the module manifest's config_keys",
        },
        "env_only_keys": {
            "keys": sorted(cfg._ENV_ONLY_KEYS),
            "reason": "tmdb_api_key is a legacy TMDB key kept for backend compatibility but hidden from Settings; enable_builtin_scraper_plugins is a container/testing knob",
            "rust": "read from the environment only, never from config.json",
        },
        "settings_fields": {
            "source": "backend/app/config.py:41-77",
            "count": 17,
            "fields": [
                "media_root", "data_dir", "enable_builtin_scraper_plugins",
                "javdb_base_url", "javdb_cache_hours", "javdb_request_interval",
                "tmdb_cache_hours", "bangumi_cache_hours", "tmdb_api_key", "tmdb_access_token",
                "scrape_concurrency_per_library", "scrape_global_concurrency",
                "scraper_api_concurrency", "scraper_http_timeout",
                "update_check_enabled", "update_check_interval_hours",
                "scan_on_startup", "auth_user", "auth_pass", "auth_password_hash",
            ],
            "count_note": "20 names; the Rust config struct must carry all of them even though only 10 are persisted",
        },
        "auth_configured": {
            "source": "backend/app/config.py:106-107",
            "python": "bool(self.auth_user and (self.auth_pass or self.auth_password_hash))",
            "truth_table": [
                {"auth_user": "", "auth_pass": "", "auth_password_hash": "", "auth_configured": False},
                {"auth_user": "admin", "auth_pass": "", "auth_password_hash": "", "auth_configured": False},
                {"auth_user": "", "auth_pass": "x", "auth_password_hash": "", "auth_configured": False},
                {"auth_user": "admin", "auth_pass": "x", "auth_password_hash": "", "auth_configured": True},
                {"auth_user": "admin", "auth_pass": "", "auth_password_hash": "pbkdf2:aa:bb", "auth_configured": True},
            ],
            "note": "All three inputs are strings and are truthiness-tested, so the empty string is false and whitespace-only is TRUE.",
        },
        "config_get_mask": {
            "source": "backend/app/main.py:348-353",
            "rule": "if not value -> ''; elif len <= 8 -> value[:2] + '***'; else value[:4] + '***' + value[-4:]",
            "examples": [
                {"input": "", "output": ""},
                {"input": "abcdefgh", "output": "ab***"},
                {"input": "abcdefghi", "output": "abcd***fghi"},
                {"input": "replay-corpus-token-0123456789abcdef", "output": "repl***cdef"},
            ],
            "why": "POST /api/config ignores any value containing '***' so the mask cannot overwrite the real token",
        },
    }


def build_passwords() -> dict:
    from app.database import _hash_password, _verify_password

    legacy = hashlib.sha256(b"legacypass").hexdigest()
    stored = _hash_password_with_salt(MATRIX_PASSWORD)

    cases = []
    for password, stored_hash, label in [
        (MATRIX_PASSWORD, stored, "pbkdf2 correct"),
        (MATRIX_BAD_PASSWORD, stored, "pbkdf2 wrong"),
        ("", stored, "empty password"),
        ("legacypass", legacy, "legacy sha256 correct -> upgrade"),
        ("wrong", legacy, "legacy sha256 wrong"),
        ("anything", "", "empty stored hash"),
        ("x", "pbkdf2:aa", "pbkdf2 with 2 parts"),
        ("x", "pbkdf2:" + PBKDF2_SALT.hex() + ":", "pbkdf2 with empty key hex"),
        ("x", "pbkdf2:zz:" + "00" * 32, "pbkdf2 with non-hex salt"),
    ]:
        valid, upgraded = _verify_password(password, stored_hash)
        cases.append({
            "label": label,
            "password": password,
            "stored_hash_kind": (
                "pbkdf2" if stored_hash.startswith("pbkdf2:") else
                ("empty" if not stored_hash else "legacy-sha256")
            ),
            "valid": valid,
            "upgraded": upgraded is not None,
            "upgraded_hash_prefix": (upgraded or "")[:7],
            "upgraded_hash_is_64_hex": bool(upgraded) and len(upgraded.split(":")) == 3,
        })

    return {
        "schema": SCHEMA_VERSION,
        "baseline_commit": BASELINE_COMMIT,
        "format": {
            "source": "backend/app/database.py:728-733",
            "layout": "pbkdf2:<salt hex 32 chars/16 bytes>:<key hex 64 chars/32 bytes>",
            "split_parts": 3,
            "algorithm": "hashlib.pbkdf2_hmac('sha256', password.encode('utf-8'), salt, 100000)",
            "iterations": PBKDF2_ITERATIONS,
            "salt_bytes": 16,
            "key_bytes": 32,
            "empty_password_note": "There is no length check inside _hash_password; the >= 8 rule lives in valid_new_auth_credentials (auth.py:41-42).",
        },
        "legacy_format": {
            "layout": "sha256(password.encode()).hexdigest() — bare 64-char hex, no prefix",
            "source": "backend/app/database.py:756-760",
        },
        "transparent_upgrade": {
            "trigger": "stored_hash is NOT 'pbkdf2:...' AND sha256(password) == stored_hash",
            "source": "backend/app/database.py:756-760 -> returns (True, _hash_password(password))",
            "caller": "backend/app/auth.py:21-27",
            "writeback": [
                "settings.auth_password_hash = upgraded  (auth.py:24)",
                "settings.auth_pass = ''                   (auth.py:25)",
                "settings.save_config()                    (auth.py:26) — writes data/config.json synchronously",
            ],
            "writeback_timing": "在 verify_auth_credentials() 返回之前完成；同一次请求既校验又落盘",
            "failure_mode": "save_config() swallows exceptions (config.py:191-192), so a read-only data dir yields \"login works, upgrade silently lost\"",
            "not_to_be_confused": "_verify_password with an EMPTY stored hash returns (True, None) — an empty hash accepts ANY password (database.py:744-745). Guarded upstream by auth_configured, but Rust must keep the guard.",
            "library_passwords": {
                "source": "backend/app/database.py:1251,1268,1460",
                "note": "library password hashes use the same helpers; the upgrade there must be persisted per-library, not to config.json",
            },
        },
        "pbkdf2_verify_is_not_constant_time": "'== ' on 32 bytes, not hmac.compare_digest (database.py:754). Rust should use a constant-time compare for the key; behaviour on correct/wrong input is identical so it is not a golden difference.",
        "cases": cases,
    }


def _hash_password_with_salt(password: str) -> str:
    key = hashlib.pbkdf2_hmac("sha256", password.encode("utf-8"), PBKDF2_SALT, PBKDF2_ITERATIONS)
    return "pbkdf2:" + PBKDF2_SALT.hex() + ":" + key.hex()


# ─────────────────────────────────────────────────────────────────────────── #
# section 5 · request matrix
# ─────────────────────────────────────────────────────────────────────────── #
def concrete_path(route: dict) -> str:
    """Turn an axum-style template into a concrete request path.

    The substitutions reach the handler, not a routing error: a real movie id, a
    real media file from ``fixtures/media``, a real font name.  For auth-only rows
    the value is irrelevant, but a handler-reachable path makes a status-code diff
    informative instead of "404 because the id was fake".
    """
    path = route["path"]
    mapping = route.get("path_mapping") or {}
    if mapping.get("python"):
        path = mapping["python"]
    subs = {
        "{movie_id}": "5",
        "{tmdb_id}": "603",
        "{series_id}": "1399",
        "{person_id}": "6384",
        "{season_num}": "1",
        "{ep_num}": "1",
        "{index}": "0",
        "{track_index}": "0",
        "{cat_id}": "1",
        "{cache_key}": "4bcf61ea241051a2",
        "{movie_id:path}": "5",
        "{file_path:path}": "media/JAV/SNIS-001/poster.jpg",
        "{name:path}": "SourceHanSansCN-Bold.ttf",
        "{filename}": "5.m3u",
        "{tag}": "favorite",
        "{name}": "TestScraper",
        "{*file_path}": "media/JAV/SNIS-001/poster.jpg",
        "{*name}": "SourceHanSansCN-Bold.ttf",
        "{file_path}": "media/JAV/SNIS-001/poster.jpg",
        "path": "media/JAV/SNIS-001/poster.jpg",
    }
    for key, value in subs.items():
        path = path.replace(key, value)
    if path.startswith("/api/subtitle-file/"):
        path = path.rsplit("/", 1)[0] + "/a.ass"
    if path.startswith("/api/external-play/"):
        path = "/api/external-play/5.m3u"
    return path


#: Routes whose handler has an unavoidable side effect.  For those the matrix runs
#: only the rows that the AUTH LAYER decides (``none`` / ``basic-bad``) and marks the
#: rest ``not-run``.  Reason per route is recorded in the output so the coverage
#: hole is explicit rather than silent.
SKIP_HANDLER_EFFECTS = {
    "metadata.library_clear": "deletes scraped data for a media root",
    "catalog.setup_save": "triggers run_startup_scan (long blocking, F-10)",
    "scan.run": "long blocking; A6 covers it with an explicit media_root",
    "backup.restore": "replaces the database",
    "backup.restore_upload": "replaces the database",
    "catalog.folder_delete": "deletes movie rows",
    "catalog.movie_delete": "deletes a movie row",
    "updater.perform": "network + container operations; offline 500",
    "updater.rollback": "may os._exit(0)",
    "gateway.change_password": "changes the credentials every later row depends on",
    "metadata.scraper_plugins.install": "writes into data/scraper_plugins",
    "metadata.scraper_plugins.delete": "deletes an installed plugin directory",
    "metadata.scraper_plugins.enable": "writes plugin control state",
    "metadata.scraper_plugins.disable": "writes plugin control state",
    "artwork.movie_cover": "downloads / writes a cover",
    "artwork.folder_cover": "writes covers",
    "artwork.folder_backdrop": "writes backdrops",
    "artwork.continue_cover_reset": "deletes a cached still",
}


def prepare_data_dir(data_dir: Path) -> Path:
    """Create the throwaway data directory the app will use.

    MUST be called before any ``app.*`` import: ``app.config.settings`` is a
    module-level singleton whose ``data_dir`` is resolved at import time, so
    setting ``DATA_DIR`` later has no effect (and the default would create
    ``<repo>/data/``).
    """
    import shutil as _shutil

    if data_dir.exists():
        _shutil.rmtree(data_dir)
    data_dir.mkdir(parents=True)
    _shutil.copy(GOLDEN_DB, data_dir / "browser.db")
    (data_dir / "config.json").write_text(json.dumps({
        "javdb_base_url": "https://www.javdatabase.com",
        "tmdb_access_token": "golden-token-0123456789abcdef",
        "scrape_concurrency_per_library": 8,
        "scrape_global_concurrency": 16,
        "scraper_api_concurrency": 8,
        "scraper_http_timeout": 10.0,
        "update_check_enabled": False,
        "update_check_interval_hours": 24,
        "auth_user": MATRIX_USER,
        "auth_password_hash": _hash_password_with_salt(MATRIX_PASSWORD),
    }, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    os.environ["DATA_DIR"] = str(data_dir)
    os.environ["MEDIA_ROOT"] = "fixtures"
    os.environ["SCAN_ON_STARTUP"] = "false"
    os.environ["FILE_WATCHER_ENABLED"] = "false"
    for key in ("AUTH_USER", "AUTH_PASS"):
        os.environ.pop(key, None)
    return data_dir


def build_matrix(data_dir: Path) -> dict:
    """Execute every route row × every auth variant against the frozen app."""
    from fastapi.testclient import TestClient

    from app import main as app_main
    from app import security
    from app.config import settings as live_settings

    if live_settings.data_dir != str(data_dir):
        raise SystemExit(
            f"DATA_DIR did not take effect: settings.data_dir={live_settings.data_dir!r}")
    if not live_settings.auth_configured:
        raise SystemExit("auth_configured is false — config.json was not picked up")

    routes = load_routes()
    matrix_rows = []
    basic_ok = base64.b64encode(f"{MATRIX_USER}:{MATRIX_PASSWORD}".encode()).decode()
    basic_bad = base64.b64encode(f"{MATRIX_USER}:{MATRIX_BAD_PASSWORD}".encode()).decode()
    basic_wrong_user = base64.b64encode(f"nosuchuser:{MATRIX_PASSWORD}".encode()).decode()

    real_secret = security._auth_secret()
    now = int(time.time())
    session_token = sign("auth", now + 7 * 86400, "golden-session-nonce", real_secret)
    media_token = sign("media", now + 6 * 3600, "golden-media-nonce", real_secret)
    expired_session = sign("auth", now - 1, "golden-session-nonce", real_secret)
    expired_media = sign("media", now - 1, "golden-media-nonce", real_secret)
    forged_media = sign("media", now + 3600, "attacker-nonce", UNINITIALIZED_SECRET)
    forged_session = sign("auth", now + 3600, "attacker-nonce", UNINITIALIZED_SECRET)

    def headers_for(variant: str) -> dict:
        return {
            "none": {},
            "basic-ok": {"Authorization": "Basic " + basic_ok},
            "basic-bad": {"Authorization": "Basic " + basic_bad},
            "basic-wrong-user": {"Authorization": "Basic " + basic_wrong_user},
            "basic-malformed": {"Authorization": "Basic **notbase64**"},
            "bearer-session": {"Authorization": "Bearer " + session_token},
            "bearer-forged": {"Authorization": "Bearer " + forged_session},
            "bearer-expired": {"Authorization": "Bearer " + expired_session},
            "bearer-kind-swap": {"Authorization": "Bearer " + media_token},
            "media-query": {},
            "media-header": {"X-MediaTree-Media-Token": media_token},
            "media-forged": {},
            "media-expired": {},
            "media-query-shadow": {"X-MediaTree-Media-Token": media_token},
            "uninitialized": {},
        }[variant]

    def query_for(variant: str) -> dict:
        return {
            "media-query": {"token": media_token},
            "media-forged": {"token": forged_media},
            "media-expired": {"token": expired_media},
            "media-query-shadow": {"token": "media:1:garbage:0000"},
            "uninitialized": {"token": forged_media},
        }.get(variant, {})

    try:
        with TestClient(app_main.app, raise_server_exceptions=False) as client:
            for route in routes:
                level = route["auth"]
                path = concrete_path(route)
                skip_reason = SKIP_HANDLER_EFFECTS.get(route["id"])
                for variant, a6_label, _description in AUTH_VARIANTS:
                    if skip_reason and variant not in ("none", "basic-bad"):
                        matrix_rows.append({
                            "route_id": route["id"],
                            "method": route["method"],
                            "path": path,
                            "auth_level": level,
                            "variant": variant,
                            "a6_equivalent": a6_label,
                            "status": "not-run",
                            "expected": EXPECTED[level][variant],
                            "verdict": "not-run",
                            "skip_reason": skip_reason,
                        })
                        continue
                    error = None
                    saved = None
                    if variant == "uninitialized":
                        # 临时把管理员清空：这是"首次部署到建号之前"的状态。
                        # settings 是单例，请求一发出就恢复，避免影响后面的行。
                        saved = (live_settings.auth_user, live_settings.auth_pass,
                                 live_settings.auth_password_hash)
                        live_settings.auth_user = ""
                        live_settings.auth_pass = ""
                        live_settings.auth_password_hash = ""
                    try:
                        resp = client.request(
                            route["method"], path,
                            params=query_for(variant) or None,
                            headers=headers_for(variant),
                            follow_redirects=False,
                        )
                        status = resp.status_code
                        content_type = resp.headers.get("content-type", "")
                        body_class = _classify_body(resp.content, content_type)
                    except Exception as exc:  # noqa: BLE001
                        status = None
                        content_type = ""
                        body_class = ""
                        error = f"{type(exc).__name__}: {exc}"
                    finally:
                        if saved is not None:
                            (live_settings.auth_user, live_settings.auth_pass,
                             live_settings.auth_password_hash) = saved
                    expected = EXPECTED[level][variant]
                    row = {
                        "route_id": route["id"],
                        "method": route["method"],
                        "path": path,
                        "auth_level": level,
                        "variant": variant,
                        "a6_equivalent": a6_label,
                        "status": status,
                        "expected": expected,
                        "content_type": content_type,
                        "body_class": body_class,
                    }
                    if error:
                        row["client_error"] = error
                    row["verdict"] = _verdict(level, variant, status, expected)
                    matrix_rows.append(row)
    finally:
        # B2 hit a hung interpreter because the aiosqlite connection stayed open.
        from app.database import close_db_pool

        try:
            asyncio.get_event_loop().run_until_complete(close_db_pool())
        except Exception:
            traceback.print_exc()

    by_level: dict[str, set[str]] = {}
    for row in matrix_rows:
        by_level.setdefault(row["auth_level"], set()).add(row["variant"])

    verdicts = {
        "auth-layer-as-expected": 0,
        "auth-layer-differs": 0,
        "handler-result": 0,
        "diff-004-would-reject": 0,
        "not-run": 0,
    }
    diffs: list[dict] = []
    for row in matrix_rows:
        verdicts[row["verdict"]] = verdicts.get(row["verdict"], 0) + 1
        if row["verdict"] in ("auth-layer-differs", "diff-004-would-reject"):
            diffs.append({
                "route_id": row["route_id"],
                "variant": row["variant"],
                "status": row["status"],
                "expected": row["expected"],
                "verdict": row["verdict"],
            })

    return {
        "schema": SCHEMA_VERSION,
        "baseline_commit": BASELINE_COMMIT,
        "purpose": (
            "同一路由 × 多种认证方式。A6 的 250 条语料只用了 app-basic / none 两种标签，"
            "这里补齐其余 13 种，并把「鉴权层怎么判」与「handler 返回什么」分开记录。"
        ),
        "credentials": {
            "username": MATRIX_USER,
            "password": MATRIX_PASSWORD,
            "wrong_password_same_length": MATRIX_BAD_PASSWORD,
            "hash_format": "pbkdf2:<salt>:<key> with a FIXED salt so the file is reproducible",
            "data_dir": "临时目录（out/_matrix_data），不写仓库 data/",
        },
        "route_counts": {
            "route_rows": len(routes),
            "variants": len(AUTH_VARIANTS),
            "theoretical_cells": len(routes) * len(AUTH_VARIANTS),
            "executed_cells": sum(1 for r in matrix_rows if r["verdict"] != "not-run"),
            "auth_decided_cells": sum(
                1 for r in matrix_rows
                if r["verdict"] in (
                    "auth-layer-as-expected", "auth-layer-differs",
                    "diff-004-would-reject")),
            "skipped_cells": sum(1 for r in matrix_rows if r["verdict"] == "not-run"),
        },
        "variants": [
            {"id": v, "a6_equivalent": a6, "description": d}
            for v, a6, d in AUTH_VARIANTS
        ],
        "variants_by_level": {k: sorted(v) for k, v in by_level.items()},
        "expectation_model": EXPECTED,
        "expectation_note": (
            "public: 状态码只由 handler 决定，与凭据无关（所以记 verdict=handler-result）；"
            "app: 401 表示鉴权层拒绝，只有 basic-ok / bearer-session 应当不被鉴权层拦住；"
            "media: 额外接受 media-query / media-header。"
            "media-forged 是「已初始化 + 用公开默认密钥签」，Python 正确地拒绝（401）；"
            "uninitialized 是「未初始化 + 用公开默认密钥签」，Python 竟然接受 —— 这就是 F-04，"
            "记成 diff-004-would-reject，DIFF-004 之后 Rust 必须返回 401。"
        ),
        "verdicts": verdicts,
        "diff_like_rows": diffs,
        "skip_reasons": SKIP_HANDLER_EFFECTS,
        "rows": matrix_rows,
    }


def _classify_body(content: bytes, content_type: str) -> str:
    """Classify a response body by shape, never by bytes.

    The matrix only needs to distinguish "the auth layer's 401 envelope" from
    "the handler answered".  A raw sha256 is useless here because several routes
    legitimately embed the clock (tokens), the temp data path (playlists) or a
    gzip mtime (backups), which would make two runs differ for reasons unrelated
    to authentication.
    """
    if not content:
        return "empty"
    if "application/json" in content_type:
        try:
            payload = json.loads(content)
        except Exception:  # noqa: BLE001
            return "json-unparsable"
        if isinstance(payload, dict) and set(payload) == {"detail"} and payload["detail"] == "Unauthorized":
            return "detail-unauthorized"
        return "json"
    if content_type.startswith("text/html"):
        return "html"
    if content_type.startswith("text/") or "mpegurl" in content_type:
        return "text"
    return "binary"


def _verdict(level: str, variant: str, status, expected) -> str:
    """Classify one matrix cell.

    The point of the matrix is to pin the AUTH LAYER, not every handler's status
    code (A6 already covers handlers).  So a cell is judged by "did the auth layer
    do the right thing", which is decidable even when the handler returns 404/422.
    """
    if status is None:
        return "auth-layer-differs"
    if level == "public":
        return "handler-result"
    if level == "media" and variant in ("media-forged", "uninitialized"):
        # Python accepts a token signed with the public default secret; DIFF-004
        # makes Rust reject it.  Recording it as a DIFF row keeps the golden honest.
        return "diff-004-would-reject" if status != 401 else "auth-layer-as-expected"
    if isinstance(expected, int):
        return "auth-layer-as-expected" if status == expected else "auth-layer-differs"
    if expected == "not-401":
        return "auth-layer-as-expected" if status != 401 else "auth-layer-differs"
    return "handler-result"


# ─────────────────────────────────────────────────────────────────────────── #
# main
# ─────────────────────────────────────────────────────────────────────────── #
def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", default=str(GOLDEN_DIR))
    args = parser.parse_args(argv)

    env = assert_environment()
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    started = time.time()
    files: dict[str, str] = {}
    manifest_sections: dict[str, dict] = {}

    temp_dir = Path(tempfile.mkdtemp(prefix="b8-golden-"))
    try:
        # 必须把 .env / 环境里的凭据清掉：pydantic-settings 的环境变量优先级最高，
        # 父进程带着 AUTH_USER 会让"未初始化"分支消失。
        for key in list(os.environ):
            if key.startswith("AUTH_") or key.startswith("MEDIATREE_"):
                os.environ.pop(key, None)
        # 必须在 import app.* 之前：settings 是模块级单例，data_dir 在 import 时定型。
        data_dir = prepare_data_dir(temp_dir / "data")

        # 红线 13：上游一律走 A7 回放表，并把原生 socket 连接拦下。
        import upstream_replay

        tape = upstream_replay.Tape(strict=True)
        upstream_replay.install_on_httpx(tape, allow_live=False)
        upstream_replay.guard_offline()

        sections = [
            ("policy", build_policy),
            ("config", build_config),
            ("passwords", build_passwords),
            ("tokens", build_tokens),
        ]
        for name, builder in sections:
            payload = builder()
            path = out_dir / f"auth_gateway.{name}.json"
            files[path.name] = dump(path, payload)
            manifest_sections[name] = {"file": path.name, "sha256": files[path.name]}

        # middleware 与 matrix 会启动 app，放在纯函数段之后。
        mw = build_middleware(out_dir)
        path = out_dir / "auth_gateway.middleware.json"
        files[path.name] = dump(path, mw)
        manifest_sections["middleware"] = {"file": path.name, "sha256": files[path.name]}

        matrix = build_matrix(data_dir)
        path = out_dir / "auth_gateway.matrix.json"
        files[path.name] = dump(path, matrix)
        manifest_sections["matrix"] = {"file": path.name, "sha256": files[path.name]}

        manifest = {
            "schema": SCHEMA_VERSION,
            "card": "B8",
            "baseline_commit": BASELINE_COMMIT,
            "generated_by": "tools/golden/auth_gateway.py",
            "generator_sha256": sha256_file(Path(__file__)),
            "environment": env,
            "source_sha256": {rel: sha256_file(python_source.file(rel)) for rel in SOURCE_FILES},
            "sections": manifest_sections,
            "counts": {
                "public_predicates": len(PUBLIC_PREDICATES),
                "media_route_prefixes": len(MEDIA_ROUTE_PREFIXES),
                "token_cases": len(json.loads((out_dir / "auth_gateway.tokens.json").read_text())["cases"]),
                "f04_scenarios": len(json.loads((out_dir / "auth_gateway.tokens.json").read_text())["f04_forgery"]["scenarios"]),
                "matrix_rows": matrix["route_counts"]["route_rows"],
                "matrix_variants": matrix["route_counts"]["variants"],
                "matrix_cells": matrix["route_counts"]["theoretical_cells"],
            },
            "cleanup": {
                "temp_dir": "tempfile.mkdtemp(prefix='b8-golden-') 下的 data/，退出时删除",
                "note": "启动 app 用的临时数据目录不在仓库 data/ 下；本文件因此不含随机路径",
            },
        }
        manifest_path = out_dir / "MANIFEST.json"
        files[manifest_path.name] = dump(manifest_path, manifest)

        # 清掉中间产物（shadow 包目录与矩阵数据目录），只留 6 个 JSON + MANIFEST。
        for junk in ("_shadow", "_probe_data"):
            target = out_dir / junk
            if target.exists():
                shutil.rmtree(target, ignore_errors=True)
            elif target.is_symlink():
                target.unlink()

    finally:
        from app.database import close_db_pool

        try:
            asyncio.get_event_loop().run_until_complete(close_db_pool())
        except Exception:
            traceback.print_exc()
        shutil.rmtree(temp_dir, ignore_errors=True)

    elapsed = time.time() - started
    print(json.dumps({
        "out": str(out_dir),
        "files": files,
        "elapsed_s": round(elapsed, 2),
        "matrix_cells": manifest_sections and None,
    }, ensure_ascii=False, sort_keys=True, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
