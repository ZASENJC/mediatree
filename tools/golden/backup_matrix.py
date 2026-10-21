#!/usr/bin/env python3.11
"""B10 · 行为矩阵：备份类型 × 数据状态，恢复 × 并发状态，恶意归档

每个场景都在一个**全新的临时 DATA_DIR** 上跑一遍（`backup_server.py` 子进程），
结论写进 JSON。设计约束与 B 车道其它金标一致：

- 全程 `MT_NET_OFFLINE=1`，上游走 `fixtures/upstream/` 回放；
- 不写主仓库的 `data/`（`--workdir` 默认落在 `tempfile.mkdtemp()`）；
- 所有时间戳、随机数不进结论（只记录是否一致、大小、integrity_check）；
- 两次运行的 sha256 必须相同（脚本自己算 MANIFEST）。

用法：
    MT_NET_OFFLINE=1 python3.11 -I tools/golden/backup_matrix.py \
        --out fixtures/golden/backup/
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import io
import json
import os
import re
import shutil
import sqlite3
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
GOLDEN_DB = REPO_ROOT / "fixtures" / "db" / "golden.db"
BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
USER = "admin"
PASS = "secret1234567"


# ── 通用工具 ────────────────────────────────────────────────────────────────

def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def canonical(value) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n"


def empty_schema_db(dest: Path, *, page_size: int | None = None) -> dict:
    """复制金标库 + 清空所有表 + VACUUM：一个"合法但空"的恢复源。"""
    shutil.copy2(GOLDEN_DB, dest)
    conn = sqlite3.connect(str(dest))
    try:
        if page_size:
            conn.execute(f"PRAGMA page_size={page_size}")
        tables = [r[0] for r in conn.execute(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'")]
        for table in tables:
            conn.execute(f'DELETE FROM "{table}"')
        conn.commit()
        conn.execute("VACUUM")
        conn.commit()
        info = {
            "path_name": dest.name,
            "size": dest.stat().st_size,
            "pages": conn.execute("PRAGMA page_count").fetchone()[0],
            "page_size": conn.execute("PRAGMA page_size").fetchone()[0],
            "integrity_check": conn.execute("PRAGMA integrity_check").fetchone()[0],
            "movie_rows": conn.execute("SELECT COUNT(*) FROM movies").fetchone()[0],
        }
    finally:
        conn.close()
    return info


def tar_members(data: bytes) -> list[dict]:
    out = []
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as tar:
        for m in tar.getmembers():
            out.append({
                "name": m.name,
                "type": "dir" if m.isdir() else ("sym" if m.issym() else
                                                 ("lnk" if m.islnk() else "file")),
                "size": m.size,
            })
    return out


def integrity_of(db_bytes: bytes | None = None, path: Path | None = None,
                 wal: bytes | None = None) -> dict:
    """在副本上做 integrity_check。绝不碰被测库本身（见 §4 的观察者效应）。"""
    with tempfile.TemporaryDirectory(prefix="b10-int-") as tmp:
        work = Path(tmp) / "browser.db"
        if path is not None:
            for suffix in ("", "-wal"):
                src = Path(str(path) + suffix)
                if src.exists():
                    shutil.copy2(src, Path(str(work) + suffix))
        else:
            work.write_bytes(db_bytes or b"")
            if wal:
                Path(str(work) + "-wal").write_bytes(wal)
        try:
            conn = sqlite3.connect(str(work))
        except sqlite3.Error as exc:
            return {"integrity_check": None, "error": f"{type(exc).__name__}: {exc}"}
        try:
            row = conn.execute("PRAGMA integrity_check").fetchone()
            result = {"integrity_check": row[0] if row else None, "error": None}
            for table in ("movies", "categories", "user_data", "tags", "library_settings"):
                try:
                    result[table] = conn.execute(
                        f'SELECT COUNT(*) FROM "{table}"').fetchone()[0]
                except sqlite3.Error as exc:
                    result[table] = f"error: {exc}"
            return result
        except sqlite3.Error as exc:
            return {"integrity_check": None, "error": f"{type(exc).__name__}: {exc}"}
        finally:
            conn.close()


def make_tar_gz(members: list[tuple[str, bytes | None, str]]) -> bytes:
    """members: (name, content|None, kind) kind ∈ file/dir/sym/lnk/absolute/zipbomb"""
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        for name, content, kind in members:
            info = tarfile.TarInfo(name=name)
            if kind == "dir":
                info.type = tarfile.DIRTYPE
                info.mode = 0o755
                tar.addfile(info)
            elif kind == "sym":
                info.type = tarfile.SYMTYPE
                linkname = content or b""
                info.linkname = linkname.decode() if isinstance(linkname, bytes) else linkname
                info.mode = 0o777
                tar.addfile(info)
            elif kind == "lnk":
                info.type = tarfile.LNKTYPE
                linkname = content or b""
                info.linkname = linkname.decode() if isinstance(linkname, bytes) else linkname
                tar.addfile(info)
            else:
                payload = content or b""
                info.size = len(payload)
                info.mode = 0o644
                tar.addfile(info, io.BytesIO(payload))
    return buf.getvalue()


# ── HTTP 客户端 ─────────────────────────────────────────────────────────────

class Client:
    def __init__(self, port: int):
        self.port = port
        self.auth = "Basic " + base64.b64encode(f"{USER}:{PASS}".encode()).decode()

    def raw(self, method: str, path: str, data: bytes | None = None,
            content_type: str | None = None, timeout: float = 900) -> dict:
        req = urllib.request.Request(
            f"http://127.0.0.1:{self.port}{path}", data=data, method=method)
        req.add_header("Authorization", self.auth)
        if content_type:
            req.add_header("Content-Type", content_type)
        started = time.time()
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                body = resp.read()
                return {"status": resp.status, "headers": dict(resp.headers),
                        "body": body, "elapsed_ms": round((time.time() - started) * 1000, 1)}
        except urllib.error.HTTPError as exc:
            body = exc.read()
            return {"status": exc.code, "headers": dict(exc.headers), "body": body,
                    "elapsed_ms": round((time.time() - started) * 1000, 1)}

    def get(self, path: str) -> dict:
        return self.raw("GET", path)

    def post_json(self, path: str, payload) -> dict:
        return self.raw("POST", path, data=json.dumps(payload).encode(),
                        content_type="application/json")

    def multipart(self, path: str, filename: str, content: bytes) -> dict:
        boundary = "----b10boundary0123456789"
        head = (
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="file"; filename="{filename}"\r\n'
            "Content-Type: application/octet-stream\r\n\r\n"
        ).encode()
        tail = f"\r\n--{boundary}--\r\n".encode()
        return self.raw("POST", path, data=head + content + tail,
                        content_type=f"multipart/form-data; boundary={boundary}")

    def json(self, path: str) -> dict:
        out = self.get(path)
        out["json"] = _load(out["body"])
        return out


def _load(body: bytes):
    try:
        return json.loads(body) if body else None
    except Exception:
        return None


def body_text(resp: dict, limit: int = 240) -> str:
    try:
        return resp["body"][:limit].decode("utf-8")
    except Exception:
        return repr(resp["body"][:limit])


# ── 场景 ────────────────────────────────────────────────────────────────────

def scenario_backup_matrix(srv, client, out: list[dict]) -> None:
    """备份类型 × 数据状态。"""
    db_path = srv.data_dir / "browser.db"

    def state() -> dict:
        sizes = {}
        for suffix in ("", "-wal", "-shm"):
            f = Path(str(db_path) + suffix)
            sizes[suffix or "db"] = f.stat().st_size if f.exists() else None
        return sizes

    # --- 状态 0：冷启动，无 WAL 未 checkpoint（池还没被写过）---
    out.append({
        "case": "backup.core.initial",
        "data_state": state(),
        "response": _summarize(client.get("/api/backup?backup_type=core"),
                               keep_body_sha256=False),
    })
    full_initial = client.get("/api/backup?backup_type=full")
    out.append({
        "case": "backup.full.initial",
        "data_state": state(),
        "response": _summarize(full_initial, keep_body_sha256=False),
        "members": tar_members(full_initial["body"]),
    })

    # 制造"已提交但在 WAL 里"的数据
    client.post_json("/api/progress/1", {"position": 120.0, "duration": 1500})
    client.post_json("/api/categories", {"name": "b10wal"})
    client.json("/api/movies?limit=1")
    wal_state = state()
    in_app_categories = client.json("/api/categories")["json"]

    core = client.get("/api/backup?backup_type=core")
    full = client.get("/api/backup?backup_type=full")

    core_offline = srv.workdir / "core_from_wal.db"
    core_offline.write_bytes(core["body"])
    full_offline = srv.workdir / "full_from_wal.tar.gz"
    full_offline.write_bytes(full["body"])
    with tarfile.open(str(full_offline), "r:gz") as tar:
        member = tar.extractfile("browser.db")
        full_db_bytes = member.read()
        full_members = [{"name": m.name,
                         "type": "dir" if m.isdir() else "file",
                         "size": m.size} for m in tar.getmembers()]

    out.append({
        "case": "backup.core.with_uncheckpointed_wal",
        "data_state": wal_state,
        "app_view": {"categories": in_app_categories,
                     "categories_count": len(in_app_categories or [])},
        "response": _summarize(core, keep_body_sha256=False),
        "extracted_integrity": integrity_of(path=core_offline),
    })
    out.append({
        "case": "backup.full.with_uncheckpointed_wal",
        "data_state": wal_state,
        "app_view": {"categories": in_app_categories,
                     "categories_count": len(in_app_categories or [])},
        "response": _summarize(full, keep_body_sha256=False),
        "members": full_members,
        "extracted_integrity": integrity_of(db_bytes=full_db_bytes),
    })



_TIMESTAMP_RE = re.compile(r"(\d{8}_\d{6})")


def _length_band(n: int) -> str:
    """把字节长度折成量级，避免把 gzip 压缩率波动当成行为差异。"""
    if n == 0:
        return "0"
    order = len(str(n)) - 1
    return f"10^{order}"


def _stable_disposition(value: str | None) -> str | None:
    """`content-disposition` 里带 `%Y%m%d_%H%M%S`，归一化成 `${TS}`。"""
    if not value:
        return value
    return _TIMESTAMP_RE.sub("${TS}", value)


def _summarize(resp: dict, *, keep_body_sha256: bool = True) -> dict:
    """只记录稳定字段。

    - `date` / `last-modified` / `etag` 一律丢弃（墙钟）；
    - `content-disposition` 的时间戳归一化；
    - `tar.gz` 的 body 字节不稳定（gzip 头带 mtime，且 tar 里嵌了真实 mtime），
      所以由调用方决定是否记录 `body_sha256`。数据库文件本身是稳定的。
    """
    headers = {k.lower(): v for k, v in resp.get("headers", {}).items()}
    return {
        "status": resp["status"],
        "content_type": headers.get("content-type"),
        "content_disposition": _stable_disposition(headers.get("content-disposition")),
        "content_length_present": headers.get("content-length") is not None,
        "body_length_band": _length_band(len(resp["body"])),
        "body_sha256": sha256_bytes(resp["body"]) if keep_body_sha256 else None,
        "body_text": body_text(resp) if resp["status"] != 200 else None,
    }


def scenario_restore_matrix(srv, client, out: list[dict]) -> None:
    """恢复 × 并发状态。"""
    db_path = srv.data_dir / "browser.db"

    def state() -> dict:
        sizes = {}
        for suffix in ("", "-wal", "-shm"):
            f = Path(str(db_path) + suffix)
            sizes[suffix or "db"] = f.stat().st_size if f.exists() else None
        return sizes

    cand = srv.data_dir / "backups" / "restore_empty.db"
    cand_info = empty_schema_db(cand)

    # R1 无写入 + 无未 checkpoint 的 WAL
    client.json("/api/movies?limit=1")
    client.post_json("/api/categories", {"name": "before_r1"})
    before = state()
    resp = client.post_json("/api/restore", {"path": str(cand)})
    out.append({
        "case": "restore.no_writer.no_wal_hold",
        "candidate": cand_info,
        "data_state_before": before,
        "response": _summarize(resp),
        "data_state_after": state(),
        "integrity_after": integrity_of(path=db_path),
        "reads_after": _reads(client),
    })

    # R2 有未 checkpoint 的 WAL（写完后立刻恢复，不 hold 外部连接）
    client.post_json("/api/categories", {"name": "before_r2"})
    client.post_json("/api/progress/1", {"position": 60.0, "duration": 1500})
    client.json("/api/movies?limit=1")
    before = state()
    resp = client.post_json("/api/restore", {"path": str(cand)})
    out.append({
        "case": "restore.no_writer.wal_present",
        "data_state_before": before,
        "response": _summarize(resp),
        "data_state_after": state(),
        "integrity_after": integrity_of(path=db_path),
        "reads_after": _reads(client),
    })

    # R3 并发写入者（走 upsert_movie，与扫描/刮削同一条路径）
    client.raw("GET", "/__b10__/start-writer?interval=0.005")
    time.sleep(0.6)
    before = state()
    before_brief = {"db_present": before["db"] is not None,
                    "wal_present": (before.get("-wal") or 0) > 0}
    resp = client.post_json("/api/restore", {"path": str(cand)})
    writer = _load(client.raw("GET", "/__b10__/stop-writer")["body"])
    out.append({
        "case": "restore.concurrent_writer",
        "data_state_before": before_brief,
        "response": _summarize(resp),
        "integrity_check": integrity_of(path=db_path).get("integrity_check"),
        "reads_after": _ids_only(_reads(client)),
        "writer_can_still_write": (writer or {}).get("ok", 0) > 0,
    })

    # R4 并发写入者 + 恢复**之后**继续写入（这是生产里"扫描没停"的等价形态）
    client.raw("GET", "/__b10__/start-writer?interval=0.005")
    time.sleep(0.4)
    resp = client.post_json("/api/restore", {"path": str(cand)})
    time.sleep(1.0)
    writer = _load(client.raw("GET", "/__b10__/stop-writer")["body"])
    integrity = integrity_of(path=db_path)
    out.append({
        "case": "restore.concurrent_writer_then_write",
        "response": _summarize(resp),
        "integrity_check": integrity.get("integrity_check"),
        "reads_after": _ids_only(_reads(client)),
        "writer_can_still_write": (writer or {}).get("ok", 0) > 0,
    })


def _ids_only(reads: dict) -> dict:
    """并发场景下响应体里的行数/ID 依赖调度，只保留状态码与是否为空。"""
    out = {}
    for path, rec in reads.items():
        body = rec.get("body", "")
        out[path] = {"status": rec["status"],
                     "empty_result": body.rstrip().endswith("[]")}
    return out


def _reads(client) -> dict:
    out = {}
    for path in ("/api/movies?limit=1", "/api/categories", "/api/folders",
                 "/api/recent-watched", "/api/detail/1", "/api/review-queue"):
        r = client.json(path)
        out[path] = {"status": r["status"], "body": body_text(r, 120)}
    return out


def scenario_f06(srv, client, out: list[dict]) -> None:
    """F-06：恢复期间仍有别的连接活着 → 旧 WAL 不被 checkpoint → 新库被旧 WAL 污染。"""
    db_path = srv.data_dir / "browser.db"

    def state() -> dict:
        sizes = {}
        for suffix in ("", "-wal", "-shm"):
            f = Path(str(db_path) + suffix)
            sizes[suffix or "db"] = f.stat().st_size if f.exists() else None
        return sizes

    cand = srv.data_dir / "backups" / "f06_empty.db"
    cand_info = empty_schema_db(cand)

    client.json("/api/movies?limit=1")
    held = _load(client.raw("GET", "/__b10__/hold-conn")["body"])
    client.post_json("/api/progress/1", {"position": 120.0, "duration": 1500})
    client.post_json("/api/categories", {"name": "b10wal"})
    before_state = state()
    before_integrity = integrity_of(path=db_path)
    before_categories = client.json("/api/categories")["json"]

    resp = client.post_json("/api/restore", {"path": str(cand)})
    after_state = state()
    after_integrity = integrity_of(path=db_path)
    reads = _reads(client)
    release = _load(client.raw("GET", "/__b10__/release-conn")["body"])

    # 再确认一次：恢复后写入者能不能继续写
    client.raw("GET", "/__b10__/start-writer?interval=0.01")
    time.sleep(0.5)
    writer = _load(client.raw("GET", "/__b10__/stop-writer")["body"])

    out.append({
        "case": "restore.f06_external_connection_holds_wal",
        "held_connection": held,
        "candidate": cand_info,
        "data_state_before": before_state,
        "integrity_before": before_integrity,
        "app_view_before": {"categories": before_categories},
        "response": _summarize(resp),
        "data_state_after": after_state,
        "integrity_after": after_integrity,
        "reads_after": reads,
        "released": release,
        "writer_can_still_write": (writer or {}).get("ok", 0) > 0,
        "writer_failed": (writer or {}).get("fail", 0) > 0,
    })


def scenario_archive_traversal(srv, client, out: list[dict]) -> None:
    """恶意归档：路径穿越 / 绝对路径 / symlink 穿越 / 硬链接 / 设备节点。"""
    outside = srv.workdir / "outside"
    outside.mkdir(exist_ok=True)
    data_root = srv.data_dir.resolve()

    def run(name: str, members, extra: dict | None = None) -> None:
        payload = make_tar_gz(members)
        before = _tree(data_root, srv.workdir)
        resp = client.multipart("/api/restore/upload", "evil.tar.gz", payload)
        after = _tree(data_root, srv.workdir)
        rec = {
            "case": name,
            "archive_members": [{"name": n, "kind": k} for n, _, k in members],
            "response": _summarize(resp),
            "outside_written": sorted(
                p for p in _relative(outside, srv.workdir)),
            "new_files": sorted(set(after) - set(before)),
            "lost_files": sorted(set(before) - set(after)),
        }
        if extra:
            rec.update(extra)
        out.append(rec)

    # A1 ../ 相对穿越
    run("archive.parent_escape", [
        ("browser.db", b"x", "file"),
        ("../outside/escaped.txt", b"ESCAPED!\n", "file"),
    ])

    # A2 绝对路径成员
    run("archive.absolute_path", [
        (str(outside / "abs_escaped.txt"), b"ABS!\n", "file"),
    ])

    # A3 symlink 穿越：先落盘一个指向外部的 symlink，再经由它写文件
    run("archive.symlink_traversal", [
        ("link", str(outside).encode(), "sym"),
        ("link/symlink_escaped.txt", b"SYMLINK!\n", "file"),
    ])

    # A4 硬链接穿越
    run("archive.hardlink_traversal", [
        ("browser.db", b"x", "file"),
        ("hard", "browser.db", "lnk"),
    ])

    # A5 只放 symlink，不带经由它的文件（看是否落盘）
    run("archive.symlink_only", [
        ("link2", str(outside).encode(), "sym"),
    ])

    # A6 zip 炸弹：高度可压缩的大文件（解压后 50 MiB）
    bomb = b"\0" * (50 * 1024 * 1024)
    resp_payload = make_tar_gz([("covers/bomb.bin", bomb, "file")])
    resp = client.multipart("/api/restore/upload", "bomb.tar.gz", resp_payload)
    out.append({
        "case": "archive.compression_bomb",
        "archive_bytes": len(resp_payload),
        "expanded_bytes": len(bomb),
        "expansion_ratio": round(len(bomb) / max(len(resp_payload), 1), 1),
        "response": _summarize(resp),
        "landed_bytes": (srv.data_dir / "covers" / "bomb.bin").stat().st_size
        if (srv.data_dir / "covers" / "bomb.bin").exists() else None,
    })

    # A7 恶意归档对现有库的影响
    out.append({
        "case": "archive.after_malicious_uploads",
        "integrity_after": integrity_of(path=srv.data_dir / "browser.db"),
        "data_state_after": {k: (srv.data_dir / k).exists()
                             for k in ("browser.db", "covers")},
    })


def _relative(root: Path, base: Path) -> list[str]:
    root, base = root.resolve(), base.resolve()
    return sorted(p.relative_to(base).as_posix() for p in root.rglob("*") if p.is_file())


def _tree(root: Path, base: Path) -> list[str]:
    root, base = root.resolve(), base.resolve()
    out = []
    for p in root.rglob("*"):
        if p.is_file():
            out.append(p.relative_to(base).as_posix())
    return sorted(out)


def scenario_path_validation(srv, client, out: list[dict]) -> None:
    """`POST /api/restore` 的 `path` 参数校验。"""
    data_root = srv.data_dir.resolve()
    inside = data_root / "backups" / "ok.db"
    empty_schema_db(inside)
    outside_file = srv.workdir / "outside.db"
    shutil.copy2(GOLDEN_DB, outside_file)
    suffix_bad = data_root / "backups" / "nota.db.txt"
    shutil.copy2(GOLDEN_DB, suffix_bad)
    symlink_inside = data_root / "backups" / "link_to_outside.db"
    if symlink_inside.exists() or symlink_inside.is_symlink():
        symlink_inside.unlink()
    symlink_inside.symlink_to(outside_file)
    rel = os.path.relpath(inside, Path.cwd())

    cases = [
        ("path.missing_key", {}),
        ("path.empty", {"path": ""}),
        ("path.null", {"path": None}),
        ("path.relative_inside_data", {"path": rel}),
        ("path.outside_data", {"path": str(outside_file)}),
        ("path.traversal_string", {"path": str(data_root / "backups" / ".." / ".." / "outside.db")}),
        ("path.bad_suffix", {"path": str(suffix_bad)}),
        ("path.no_suffix", {"path": "/etc/passwd"}),
        ("path.symlink_inside", {"path": str(symlink_inside)}),
        ("path.not_found", {"path": str(data_root / "backups" / "nope.db")}),
        ("path.dir_not_file", {"path": str(data_root / "backups")}),
        ("path.gz_inside", {"path": str(data_root / "backups" / "nota.gz")}),
        ("path.uppercase_suffix", {"path": str(data_root / "backups" / "big.DB")}),
    ]
    for name, payload in cases:
        if name == "path.uppercase_suffix":
            shutil.copy2(GOLDEN_DB, data_root / "backups" / "big.DB")
        if name == "path.gz_inside":
            (data_root / "backups" / "nota.gz").write_bytes(b"not a gzip\n")
        resp = client.post_json("/api/restore", payload)
        out.append({
            "case": name,
            "payload": payload,
            "response": _summarize(resp),
        })


def scenario_upload_validation(srv, client, out: list[dict]) -> None:
    """`POST /api/restore/upload` 的输入边界。"""
    cases = [
        ("upload.no_file", None, None),
        ("upload.bad_suffix_txt", "backup.txt", b"hello"),
        ("upload.bad_suffix_noext", "backup", b"hello"),
        ("upload.db_not_sqlite", "backup.db", b"not a database at all" * 100),
        ("upload.gz_not_tar", "backup.tar.gz", b"\x1f\x8b\x08\x00garbage"),
        ("upload.tgz_suffix", "backup.tgz", b"\x1f\x8b\x08\x00garbage"),
        ("upload.empty_db", "backup.db", b""),
    ]
    for name, filename, content in cases:
        if filename is None:
            resp = client.raw("POST", "/api/restore/upload", data=b"",
                              content_type="application/json")
        else:
            resp = client.multipart("/api/restore/upload", filename, content)
        out.append({
            "case": name,
            "filename": filename,
            "content_bytes": len(content or b""),
            "response": _summarize(resp),
            "integrity_after": integrity_of(path=srv.data_dir / "browser.db"),
        })


# ── 主流程 ──────────────────────────────────────────────────────────────────

_NORMALIZERS = (
    (re.compile(r"/private/var/folders/[^\"\s]+?/T/b10-[A-Za-z0-9_\-]+"), "${WORKDIR}"),
    (re.compile(r"/var/folders/[^\"\s]+?/T/b10-[A-Za-z0-9_\-]+"), "${WORKDIR}"),
    (re.compile(r"\d{8}_\d{6}"), "${TS}"),
    (re.compile(r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}"), "${DATETIME}"),
)


def _normalize(value):
    """把临时目录、时间戳归一化，保证两次运行逐字节一致（DIFF-012 的做法）。"""
    if isinstance(value, str):
        for pattern, token in _NORMALIZERS:
            value = pattern.sub(token, value)
        return value
    if isinstance(value, list):
        return [_normalize(v) for v in value]
    if isinstance(value, dict):
        return {k: _normalize(v) for k, v in value.items()}
    return value


def main() -> int:
    import argparse as _ap
    import sys as _sys
    _sys.path.insert(0, str(Path(__file__).resolve().parent))
    from backup_f06_repro import Server

    ap = _ap.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--workdir", default="")
    args = ap.parse_args()

    if os.environ.get("MT_NET_OFFLINE") != "1":
        print("必须先设置 MT_NET_OFFLINE=1（红线 13）", file=_sys.stderr)
        return 2

    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    results: dict = {
        "schema": "mediatree.golden.backup/1",
        "baseline_commit": BASELINE_COMMIT,
        "python_sources": [
            "backend/app/routers/backup.py",
            "backend/app/database.py",
            "backend/app/config.py",
            "backend/app/security.py",
        ],
        "sections": {},
    }

    def run_section(name: str, fn, need_media: bool = False):
        work = Path(tempfile.mkdtemp(prefix=f"b10-{name}-"))
        with Server(work) as srv:
            client = Client(srv.port)
            out: list[dict] = []
            fn(srv, client, out)
            results["sections"][name] = out
            print(f"[{name}] {len(out)} 个场景 ✔")

    run_section("backup_matrix", scenario_backup_matrix)
    run_section("restore_matrix", scenario_restore_matrix)
    run_section("f06", scenario_f06)
    run_section("archive_traversal", scenario_archive_traversal)
    run_section("path_validation", scenario_path_validation)
    run_section("upload_validation", scenario_upload_validation)

    results = _normalize(results)
    files = {}
    for name, rows in results["sections"].items():
        text = canonical(rows)
        (out_dir / f"{name}.json").write_text(text, encoding="utf-8")
        files[f"{name}.json"] = {"sha256": sha256_bytes(text.encode()), "bytes": len(text.encode())}

    print(json.dumps({k: v["sha256"] for k, v in files.items()}, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
