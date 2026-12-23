"""在 `$DATA_DIR` 上执行 Python 版的备份与恢复，由 roundtrip.rs 调用。"""

import asyncio
import json
import sqlite3
import sys
from pathlib import Path

from fastapi import UploadFile

from app.config import settings
from app.database import close_db_pool, init_db
from app.routers.backup import api_backup, api_restore_upload


async def backup(kind: str, target: str) -> None:
    await init_db()
    response = await api_backup(kind)
    path = getattr(response, "path", None)
    Path(target).write_bytes(Path(path).read_bytes() if path else response.body)


async def restore(source: str) -> None:
    await init_db()
    with open(source, "rb") as file:
        print(json.dumps(await api_restore_upload(UploadFile(file, filename=source))))


def dump() -> None:
    db = sqlite3.connect(settings.db_path)
    names = [row[0] for row in db.execute(
        "SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")]
    print(json.dumps({
        name: sorted((list(row) for row in db.execute(f"SELECT * FROM {name}")), key=repr)
        for name in names
    }))


async def run(command: str, arguments: list[str]) -> None:
    try:
        await {"backup": backup, "restore": restore}[command](*arguments)
    finally:
        # 连接的线程不结束，进程就不会退出。
        await close_db_pool()


command, *arguments = sys.argv[1:]
if command == "dump":
    dump()
else:
    asyncio.run(run(command, arguments))
