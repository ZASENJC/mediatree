"""把冻结的 Python 后端和 Rust 应用放进同一个临时目录里启动。

两边共用：一份媒体（mtime 固定）、一份前端、同样的初始数据库与配置、同一份上游录制。
两边都不能访问外网：Python 由 http_corpus_server.py 封住，Rust 不带 mt-net/online 构建。
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from base64 import b64encode
from pathlib import Path

import upstream

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "golden"))
import python_source  # noqa: E402

REPO = Path(__file__).resolve().parents[2]
PYTHON = python_source.root()  # MT_PARITY_PYTHON 指定的目录，里面有 backend/
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "rust/target"))
APP = TARGET / "parity-app"
BUILT_FROM = TARGET / "parity-app.source"
HARNESS = TARGET / "debug/contract-harness"
FIXED_MTIME = 1577836800  # 夹具约定的 2020-01-01T00:00:00Z，movies.created_at 由它得出
USER, PASSWORD = "admin", "CorpusPass123"  # 语料录制时的账号
PAGE = "<!doctype html><title>MediaTree</title><div id=root></div>\n"


def build() -> None:
    """构建两边需要的程序并组装 Rust 应用目录。"""
    cargo = ["nice", "cargo"]
    rust = REPO / "rust"
    for name in ("bangumi", "tmdb", "javdatabase"):
        run(cargo + ["build", "--locked", "--release", "--target", "wasm32-wasip2",
                     "--manifest-path", str(rust / "plugins" / name / "Cargo.toml")], rust)
    run(cargo + ["build", "--locked", "--workspace", "--bins"], rust)
    harness = rust / "tools/contract-harness"
    run(cargo + ["build", "--locked", "--manifest-path", str(harness / "Cargo.toml")], harness)
    source = source_state()
    BUILT_FROM.unlink(missing_ok=True)
    if APP.is_dir():
        shutil.rmtree(APP)
    with tempfile.TemporaryDirectory() as page:
        write_page(Path(page))
        run([str(TARGET / "debug/xtask"), "bundle", "--platform", "linux-amd64",
             "--bin-dir", str(TARGET / "debug"),
             "--wasm-dir", str(TARGET / "wasm32-wasip2/release"),
             "--frontend", page, "--out", str(APP)], rust)
    BUILT_FROM.write_text(source)


def source_state() -> str:
    """新版源码的内容，包括还没提交的改动。"""
    def git(*command: str) -> bytes:
        return subprocess.run(["git", *command], cwd=REPO, check=True, timeout=60,
                              stdout=subprocess.PIPE).stdout
    parts = ("rust", "contracts")
    trees = git("rev-parse", *(f"HEAD:{part}" for part in parts))
    return hashlib.sha256(trees + git("diff", "HEAD", "--", *parts)).hexdigest()


def check_built() -> None:
    """`--no-build` 时确认程序是用现在的源码组装的。只运行 cargo build 不会更新 parity-app。"""
    if not BUILT_FROM.is_file() or BUILT_FROM.read_text() != source_state():
        raise SystemExit(f"{APP} 不是用现在的源码构建的，请去掉 --no-build 重新运行")


def run(command: list[str], cwd: Path) -> None:
    subprocess.run(command, cwd=cwd, check=True, timeout=3600, stdin=subprocess.DEVNULL)


def write_page(dist: Path) -> None:
    """对比不关心真正的页面，两边用同一份占位前端。"""
    (dist / "assets").mkdir(parents=True)
    (dist / "fonts").mkdir()
    (dist / "index.html").write_text(PAGE)
    (dist / "assets/app.js").write_text("export {}\n")
    (dist / "fonts/fallback.woff2").write_bytes(b"wOF2 placeholder")
    for logo in ("login-logo.png", "site-logo.png"):
        shutil.copy(REPO / "frontend/public" / logo, dist / logo)


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


class World:
    """一次对比用的临时目录。`with World() as world:` 结束时停掉进程并删除目录。"""

    def __init__(self) -> None:
        self._temporary = tempfile.TemporaryDirectory(prefix="mt-parity-")
        self.root = Path(self._temporary.name).resolve()
        # 内部套接字要求上级目录都不可由同组写入，路径也有长度上限，所以固定放在 /tmp。
        self._sockets = tempfile.TemporaryDirectory(prefix="mt-parity-", dir="/tmp")
        self.fixtures = self.root / "fixtures"
        self.sides: list[Side] = []

    def __enter__(self) -> "World":
        signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))  # 被 timeout 终止时也要清理
        try:
            self._prepare()
        except BaseException:
            self.__exit__()
            raise
        return self

    def __exit__(self, *_exc) -> None:
        for side in self.sides:
            side.stop()
        self._sockets.cleanup()
        self._temporary.cleanup()

    def _prepare(self) -> None:
        shutil.copytree(REPO / "fixtures", self.fixtures)
        fix_mtime(self.fixtures / "media")
        make_absolute(self.fixtures)
        upstream.extend(self.fixtures / "upstream")
        # 后端复制出来运行，才能配占位前端，也不在仓库里留下 __pycache__。
        python = self.root / "python"
        ignore = shutil.ignore_patterns("__pycache__", "tests", "data")
        shutil.copytree(PYTHON / "backend", python / "backend", ignore=ignore)
        shutil.copytree(REPO / "tools/golden", python / "tools/golden", ignore=ignore)
        shutil.copy(REPO / "VERSION", python / "VERSION")
        (python / "fixtures").symlink_to(self.fixtures)
        write_page(python / "frontend/dist")

    def corpus_data(self, name: str) -> Path:
        """语料要求的初始数据目录，已经有管理员。

        语料从“有媒体库、没有管理员”开始，Rust 会把它当成账号丢失而拒绝建号（CCR-006）。
        首次建号另在空数据库上对比。
        """
        data = self.root / name
        subprocess.run([str(HARNESS), "bootstrap", "--data-dir", str(data),
                        "--repo-root", str(self.root)], check=True, timeout=60,
                       stdout=subprocess.DEVNULL)
        config = json.loads((data / "config.json").read_text())
        salt = bytes(16)
        key = hashlib.pbkdf2_hmac("sha256", PASSWORD.encode(), salt, 100_000)
        config |= {"auth_user": USER, "auth_password_hash": f"pbkdf2:{salt.hex()}:{key.hex()}"}
        (data / "config.json").write_text(json.dumps(config, indent=2))
        return data

    def python(self, data: Path, **environment: str) -> "Side":
        base = self.root / "python"
        port = free_port()
        return self._start("python", port, data, [
            sys.executable, str(base / "tools/golden/http_corpus_server.py"), "--port", str(port),
            "--log-level", "error",  # 日志里要有未处理的异常
        ], {"PYTHONPATH": f"{base}/backend:{base}/tools/golden", "PYTHONUNBUFFERED": "1",
            python_source.VARIABLE: str(base),
            **environment})

    def rust(self, data: Path, **environment: str) -> "Side":
        port = free_port()
        app = self._rust_app(port)
        return self._start("rust", port, data, [str(app / "bin/mt-host")], {
            "MEDIATREE_BASE_DIR": str(app),
            "MT_RUN_ROOT": f"{self._sockets.name}/{port}",
            "PORT": str(port),
            "MT_NET_REPLAY_DIR": str(self.fixtures / "upstream"),
            **environment,
        })

    def _rust_app(self, port: int) -> Path:
        """host 总让网关监听所有网卡，这里换成只监听本机。"""
        app = self.root / f"app-{port}"
        (app / "bin").mkdir(parents=True)
        for entry in APP.iterdir():
            if entry.name != "bin":
                (app / entry.name).symlink_to(entry)
        for program in (APP / "bin").iterdir():
            if program.name != "mt-gateway":
                (app / "bin" / program.name).symlink_to(program)
        gateway = app / "bin/mt-gateway"
        gateway.write_text(
            f'#!/bin/sh\nMT_LISTEN=127.0.0.1:{port} exec "{APP}/bin/mt-gateway"\n')
        gateway.chmod(0o755)
        return app

    def _start(self, name: str, port: int, data: Path, command: list[str],
               environment: dict[str, str]) -> "Side":
        base = {
            "PATH": os.environ["PATH"], "HOME": str(self.root), "TZ": "UTC", "LANG": "C.UTF-8",
            "DATA_DIR": str(data), "MEDIA_ROOT": str(self.fixtures), "MT_NET_OFFLINE": "1",
            "SCAN_ON_STARTUP": "false", "FILE_WATCHER_ENABLED": "false",
        }
        log = self.root / f"{name}-{port}.log"
        side = Side(name, port, data, log, command, {**base, **environment}, self.root)
        self.sides.append(side)
        side.start()
        return side


class Side:
    """其中一边的进程。"""

    def __init__(self, name: str, port: int, data: Path, log: Path, command: list[str],
                 environment: dict[str, str], cwd: Path) -> None:
        self.name, self.port, self.data, self.log = name, port, data, log
        self.url = f"http://127.0.0.1:{port}"
        self._command, self._environment, self._cwd = command, environment, cwd
        self._process: subprocess.Popen | None = None

    def start(self) -> None:
        with self.log.open("ab") as log:
            self._process = subprocess.Popen(
                self._command, cwd=self._cwd, env=self._environment, stdin=subprocess.DEVNULL,
                stdout=log, stderr=log, start_new_session=True)
        deadline = time.monotonic() + 120
        while not self.ready():
            if self._process.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError(f"{self.name} 没有启动成功：\n{self.log.read_text()[-4000:]}")
            time.sleep(0.2)

    def ready(self) -> bool:
        if self._status("/api/health") != 200:
            return False
        if self.name == "python":
            return True
        # 没有账号时问不到 /api/modules，所以看 host 的日志。插件编译 Wasm 最慢。
        states = dict(re.findall(r" host: (\S+)@\d+：\S+ → (\w+)", self.log.read_text()))
        return "plugin-tmdb" in states and set(states.values()) == {"ready"}

    def call(self, method: str, path: str, body=None, *, auth: tuple[str, str] | None = None,
             headers: dict[str, str] | None = None, query: dict[str, str] | None = None,
             upload: tuple[str, bytes] | None = None) -> tuple[int, bytes]:
        """发一个请求，返回状态码和正文。`upload` 是 (文件名, 内容)，按表单字段 file 上传。"""
        headers = dict(headers or {})
        payload = None
        if auth:
            headers["Authorization"] = "Basic " + b64encode(":".join(auth).encode()).decode()
        if upload:
            headers["Content-Type"] = "multipart/form-data; boundary=parity"
            payload = (f'--parity\r\nContent-Disposition: form-data; name="file"; '
                       f'filename="{upload[0]}"\r\n\r\n').encode() + upload[1] + b"\r\n--parity--\r\n"
        elif body is not None:
            headers["Content-Type"] = "application/json"
            payload = json.dumps(body).encode()
        url = self.url + path + ("?" + urllib.parse.urlencode(query) if query else "")
        request = urllib.request.Request(url, payload, headers, method=method)
        try:
            with urllib.request.urlopen(request, timeout=300) as response:
                return response.status, response.read()
        except urllib.error.HTTPError as error:
            return error.code, error.read()

    def _status(self, path: str) -> int:
        try:
            with urllib.request.urlopen(self.url + path, timeout=5) as response:
                return response.status
        except urllib.error.HTTPError as error:
            return error.code
        except OSError:
            return 0

    def stop(self) -> None:
        process = self._process
        if process is None:
            return
        if process.poll() is None:
            process.send_signal(signal.SIGTERM)
            try:
                process.wait(20)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait(10)
        self._process = None


def make_absolute(fixtures: Path) -> None:
    """夹具库和语料里的媒体路径是相对仓库根的，Rust 只接受绝对路径（正式部署也是绝对的）。"""
    database = sqlite3.connect(fixtures / "db/user-state.db")
    for (table,) in database.execute(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'").fetchall():
        for column in [row[1] for row in database.execute(f'PRAGMA table_info("{table}")')]:
            database.execute(
                f'UPDATE "{table}" SET "{column}" = ? || substr("{column}", 9) '
                f'WHERE "{column}" LIKE \'fixtures/%\'', (str(fixtures),))
    database.commit()
    database.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    database.close()
    for corpus in (fixtures / "http-corpus").glob("*.jsonl"):
        cases = [json.loads(line) for line in corpus.read_text().splitlines()]
        for case in cases:
            for part in ("query", "body"):
                case["request"][part] = absolute(case["request"][part], fixtures)
        corpus.write_text("".join(json.dumps(case, ensure_ascii=False) + "\n" for case in cases))


def absolute(value, fixtures: Path):
    if isinstance(value, dict):
        return {key: absolute(item, fixtures) for key, item in value.items()}
    if isinstance(value, list):
        return [absolute(item, fixtures) for item in value]
    if isinstance(value, str) and value.startswith("fixtures/"):
        return str(fixtures) + value[len("fixtures"):]
    return value


def fix_mtime(root: Path) -> None:
    for path in [*root.rglob("*"), root]:
        os.utime(path, (FIXED_MTIME, FIXED_MTIME))
