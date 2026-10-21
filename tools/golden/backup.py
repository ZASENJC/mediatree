#!/usr/bin/env python3.11
"""B10 · 备份与恢复 —— 金标总入口

依次跑三个取证脚本，把结果落到 `fixtures/golden/backup/`：

| 脚本 | 产出 | 回答的问题 |
|---|---|---|
| `backup_matrix.py` | `backup_matrix.json` / `restore_*.json` / `archive_traversal.json` / `path_validation.json` / `upload_validation.json` / `f06.json` | 备份类型 × 数据状态、恢复 × 并发、恶意归档、参数校验 |
| `backup_f06.py` | `f06_repro.json` | F-06 的三种最小复现（可被 E15 直接照做） |
| `backup_memory.py` | `memory.json` | K-01 的内存问题量化（三轮取中位数） |

设计约束（`docs/rust-refactor/08-verification.md` §3）：

- 全程 `MT_NET_OFFLINE=1`，上游走 `fixtures/upstream/` 回放，不触网；
- 每个场景一个全新临时 DATA_DIR，**不写主仓库 `data/`**；
- 输出 UTF-8、`sort_keys`、`\n` 结尾；时间戳、临时路径、gzip 头、并发行数一律
  归一化或折成量级，两次运行逐字节一致（DIFF-012 的做法）；
- 不加 `--keep` 时，临时目录用完即删。

用法：

    MT_NET_OFFLINE=1 python3.11 -I tools/golden/backup.py --out fixtures/golden/backup/
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
BASELINE_COMMIT = "7975fff6be395f3505728a189ac67b1c86ff1b74"
GOLDEN_DIR = REPO_ROOT / "fixtures" / "golden" / "backup"

SECTIONS = (
    ("backup_matrix.py", ["--out", "{out}"]),
    ("backup_f06.py", ["--out", "{out}"]),
    ("backup_memory.py", ["--out", "{out}"]),
)


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def canonical(value) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, indent=2) + "\n"


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(GOLDEN_DIR))
    args = ap.parse_args()

    if os.environ.get("MT_NET_OFFLINE") != "1":
        print("必须先设置 MT_NET_OFFLINE=1（06-collaboration.md 红线 13）", file=sys.stderr)
        return 2

    out_dir = Path(args.out).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)
    for name, sub_args in SECTIONS:
        argv = [sys.executable, "-I", str(REPO_ROOT / "tools" / "golden" / name)]
        argv += [a.format(out=str(out_dir)) for a in sub_args]
        print(f"▶ {name}")
        proc = subprocess.run(argv, cwd=str(REPO_ROOT), text=True,
                              capture_output=True, env=dict(os.environ))
        if proc.returncode != 0:
            print(proc.stdout[-4000:], file=sys.stderr)
            print(proc.stderr[-4000:], file=sys.stderr)
            return proc.returncode
        print(proc.stdout.rstrip().splitlines()[-1] if proc.stdout.strip() else "")

    files = {}
    for path in sorted(out_dir.glob("*.json")):
        if path.name == "MANIFEST.json":
            continue
        files[path.name] = {"sha256": sha256_file(path), "bytes": path.stat().st_size}

    manifest = {
        "schema": "mediatree.golden.backup/1",
        "baseline_commit": BASELINE_COMMIT,
        "generator": "tools/golden/backup.py",
        "servers": ["tools/golden/backup_server.py"],
        "probes": ["tools/golden/backup_f06_repro.py", "tools/golden/backup_matrix.py",
                   "tools/golden/backup_f06.py", "tools/golden/backup_memory.py"],
        # 人工复核工具（输出不做归一化，不进金标）：
        #   tools/golden/backup_f06_scan.py —— 真实 /api/scan 并发时的现场证据
        "python_sources": [
            {"path": "backend/app/routers/backup.py", "scope": "全部 3 个路由 + 2 个辅助函数"},
            {"path": "backend/app/database.py", "scope": "get_db_pool / close_db_pool / init_db / upsert_movie"},
            {"path": "backend/app/config.py", "scope": "data_dir / db_path / covers_dir"},
            {"path": "backend/app/security.py", "scope": "AuthMiddleware 白名单"},
            {"path": "backend/app/db/migrations.py", "scope": "init_schema（restore 后重建池时调用）"},
        ],
        "input_db": {"path": "fixtures/db/golden.db", "sha256": sha256_file(
            REPO_ROOT / "fixtures" / "db" / "golden.db")},
        "files": files,
        "conventions": {
            "timestamps": "响应头 date / last-modified / etag 不记录；content-disposition 里的 "
                          "%Y%m%d_%H%M%S 归一化为 ${TS}；响应体里的 datetime 归一化为 ${DATETIME}",
            "paths": "临时 DATA_DIR / WORKDIR 归一化为 ${WORKDIR}",
            "sizes": "tar.gz 的压缩长度只记录量级（10^N），字节级长度不具可比性",
            "concurrency": "并发场景只记录状态码、是否空结果、能否继续写、integrity_check",
            "network": "MT_NET_OFFLINE=1，上游走 fixtures/upstream 回放",
            "data_dir": "每个场景一个全新临时目录，用完删除；不触碰主仓库 data/",
        },
    }
    (out_dir / "MANIFEST.json").write_text(canonical(manifest), encoding="utf-8")
    print("\n== MANIFEST ==")
    print(json.dumps(files, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
